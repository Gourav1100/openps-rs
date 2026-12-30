use block2::RcBlock;
use objc2::runtime::Bool;
use objc2::{class, msg_send};
use objc2_foundation::NSString;
use openps_audio::microphone::Capture;
use openps_core::{events::AppEvent, types::SessionState, Core};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

#[link(name = "AVFoundation", kind = "framework")]
extern "C" {}

#[derive(Default)]
struct Active {
    generation: u64,
    capture: Option<Capture>,
}

#[derive(Default)]
pub(crate) struct State(Mutex<Active>);

pub(crate) fn stop(app: &AppHandle) {
    if let Some(state) = app.try_state::<State>() {
        let capture = if let Ok(mut active) = state.0.lock() {
            active.generation = active.generation.wrapping_add(1);
            active.capture.take()
        } else {
            None
        };
        drop(capture);
    }
}

pub(crate) fn on_event(app: &AppHandle, event: &AppEvent) {
    match event {
        AppEvent::Session(state) if !matches!(state, SessionState::Connected { .. }) => stop(app),
        AppEvent::Control { kind, detail }
            if kind == "microphone_blocked"
                || kind == "control_closed"
                || (matches!(kind.as_str(), "display_status" | "streamable") && detail == "false") =>
        {
            stop(app);
            let _ = app.emit("openps://microphone-off", ());
        }
        _ => {}
    }
}

async fn request_permission(app: &AppHandle) -> Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let audio = NSString::from_str("soun"); // AVMediaTypeAudio
                                                // SAFETY: The Objective-C selectors are declared by AVCaptureDevice and return NSInteger/void.
        unsafe {
            let status: isize = msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: &*audio];
            if status == 0 {
                let reply = RcBlock::new(move |granted: Bool| {
                    let _ = tx.send(granted.as_bool());
                });
                let _: () =
                    msg_send![class!(AVCaptureDevice), requestAccessForMediaType: &*audio, completionHandler: &*reply];
            } else {
                let _ = tx.send(status == 3);
            }
        }
    })
    .map_err(|e| e.to_string())?;
    let result = tauri::async_runtime::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(120)))
        .await
        .map_err(|e| e.to_string())?;
    match result {
        Ok(true) => Ok(()),
        Ok(false) => {
            Err("Allow OpenPS to use the microphone in System Settings → Privacy & Security → Microphone.".into())
        }
        Err(_) => Err("Microphone permission request timed out.".into()),
    }
}

#[tauri::command]
pub(crate) async fn set_microphone(app: AppHandle, enabled: bool) -> Result<bool, String> {
    if !enabled {
        stop(&app);
        return Ok(false);
    }
    if crate::demo_requested() || !app.state::<Core>().microphone_available() {
        return Err("Microphone input is unavailable for this session.".into());
    }
    let generation = {
        let state = app.state::<State>();
        let mut active = state.0.lock().map_err(|_| "Microphone state unavailable.")?;
        if active.capture.is_some() {
            return Ok(true);
        }
        active.generation = active.generation.wrapping_add(1);
        active.generation
    };
    request_permission(&app).await?;
    let state = app.state::<State>();
    let mut active = state.0.lock().map_err(|_| "Microphone state unavailable.")?;
    if active.generation != generation {
        return Ok(false);
    }
    let mic = app.state::<Core>().open_microphone().ok_or("The session no longer accepts microphone input.")?;
    let handle = app.clone();
    let capture = Capture::start(mic, move |error| {
        let ui = handle.clone();
        let _ = handle.run_on_main_thread(move || {
            let state = ui.state::<State>();
            let capture = if let Ok(mut active) = state.0.lock() {
                if active.generation != generation {
                    return;
                }
                active.capture.take()
            } else {
                None
            };
            drop(capture);
            let _ = ui.emit("openps://microphone-off", error);
        });
    })?;
    active.capture = Some(capture);
    Ok(true)
}
