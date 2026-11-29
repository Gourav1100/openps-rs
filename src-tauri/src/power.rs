use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSString};
use openps_core::Core;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Mutex;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPMAssertionCreateWithName(kind: *const c_void, level: u32, reason: *const c_void, id: *mut u32) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}

struct Assertion(u32);

impl Drop for Assertion {
    fn drop(&mut self) {
        // SAFETY: The guard owns an assertion returned by IOPMAssertionCreateWithName.
        unsafe { IOPMAssertionRelease(self.0) };
    }
}

#[derive(Default)]
pub(crate) struct DisplayAssertion(Mutex<Option<Assertion>>);

impl DisplayAssertion {
    pub(crate) fn update(&self, connected: bool) {
        let Ok(mut assertion) = self.0.lock() else { return };
        if !connected {
            *assertion = None;
        } else if assertion.is_none() {
            let kind = NSString::from_str("PreventUserIdleDisplaySleep");
            let reason = NSString::from_str("OpenPS Remote Play");
            let mut id = 0;
            // SAFETY: NSString bridges to CFStringRef. The pointers are valid for this call.
            let status = unsafe {
                IOPMAssertionCreateWithName(
                    Retained::as_ptr(&kind).cast(),
                    255,
                    Retained::as_ptr(&reason).cast(),
                    &mut id,
                )
            };
            if status == 0 {
                *assertion = Some(Assertion(id));
            } else {
                log::warn!("could not hold display awake ({status})");
            }
        }
    }
}

struct SleepObserver {
    center: Retained<NSNotificationCenter>,
    token: Retained<AnyObject>,
}

impl Drop for SleepObserver {
    fn drop(&mut self) {
        // SAFETY: token is the observer registered on this center.
        unsafe { self.center.removeObserver(&self.token) };
    }
}

thread_local! {
    static SLEEP_OBSERVER: std::cell::RefCell<Option<SleepObserver>> = const { std::cell::RefCell::new(None) };
}

/// Called once from Tauri setup on the main thread.
pub(crate) fn observe_sleep(core: Core, app: tauri::AppHandle) {
    let name = NSString::from_str("NSWorkspaceWillSleepNotification");
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        crate::microphone::stop(&app);
        openps_core::netlink::invalidate_link_cache();
        let _ = core.disconnect();
    });
    // SAFETY: setup runs on the main thread. NSWorkspace provides an NSNotificationCenter.
    unsafe {
        let workspace: Retained<AnyObject> = msg_send![class!(NSWorkspace), sharedWorkspace];
        let center: Retained<NSNotificationCenter> = msg_send![&*workspace, notificationCenter];
        let token = center.addObserverForName_object_queue_usingBlock(Some(&name), None, None, &block);
        SLEEP_OBSERVER.with(|observer| *observer.borrow_mut() = Some(SleepObserver { center, token: token.into() }));
    }
}
