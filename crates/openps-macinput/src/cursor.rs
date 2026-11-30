pub use openps_input_host::cursor::{Cursor, NullCursor};

#[cfg(target_os = "macos")]
pub use mac::MacCursor;

#[cfg(target_os = "macos")]
mod mac {
    use super::Cursor;
    use block2::RcBlock;
    use dispatch2::DispatchQueue;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSEvent, NSEventMask};
    use openps_input_host::cursor::MouseDeltas;
    use std::cell::RefCell;
    use std::ptr::NonNull;
    use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
    use std::time::Instant;

    #[derive(Default)]
    struct Capture {
        engaged: bool,
        deltas: MouseDeltas,
    }

    type Listener = Weak<Mutex<Capture>>;
    fn listeners() -> &'static Mutex<Vec<Listener>> {
        static LISTENERS: OnceLock<Mutex<Vec<Listener>>> = OnceLock::new();
        LISTENERS.get_or_init(Mutex::default)
    }

    thread_local! {
        // AppKit owns the callback; the token is installed/removed only on the main thread.
        static MONITOR: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    }

    fn on_main(job: impl FnOnce(MainThreadMarker) + Send + 'static) {
        if let Some(mtm) = MainThreadMarker::new() {
            job(mtm);
        } else {
            // Never wait here: the main thread may be waiting for input-thread startup/shutdown.
            DispatchQueue::main().exec_async(move || {
                job(MainThreadMarker::new().expect("main queue executes on the main thread"));
            });
        }
    }

    fn record_motion(event: &NSEvent, at: Instant) {
        // CGRemoteOperation.h guarantees deltas even when disassociation fixes the absolute location.
        let (dx, dy) = (event.deltaX(), event.deltaY());
        let mut listeners = listeners().lock().unwrap_or_else(PoisonError::into_inner);
        listeners.retain(|listener| {
            let Some(capture) = listener.upgrade() else { return false };
            let mut capture = capture.lock().unwrap_or_else(PoisonError::into_inner);
            if capture.engaged {
                capture.deltas.push(dx, dy, at);
            }
            true
        });
    }

    fn install_monitor(_mtm: MainThreadMarker) {
        MONITOR.with(|monitor| {
            if monitor.borrow().is_some() {
                return;
            }
            let handler = RcBlock::new(|event: NonNull<NSEvent>| {
                let at = Instant::now();
                let event_ref = unsafe { event.as_ref() };
                record_motion(event_ref, at);
                event.as_ptr() // observe only: never swallow AppKit/WebView input
            });
            *monitor.borrow_mut() = unsafe {
                NSEvent::addLocalMonitorForEventsMatchingMask_handler(
                    NSEventMask::MouseMoved
                        | NSEventMask::LeftMouseDragged
                        | NSEventMask::RightMouseDragged
                        | NSEventMask::OtherMouseDragged,
                    &handler,
                )
            };
            if monitor.borrow().is_none() {
                log::warn!("mouse_capture_unavailable: AppKit could not install the local motion monitor; mouse movement will not be captured");
            }
        });
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    extern "C" {
        fn CGAssociateMouseAndMouseCursorPosition(connected: u32) -> i32;
        fn CGWarpMouseCursorPosition(p: CGPoint) -> i32;
        fn CGDisplayHideCursor(display: u32) -> i32;
        fn CGDisplayShowCursor(display: u32) -> i32;
    }

    pub struct MacCursor {
        engaged: bool,
        want_hide: bool,
        hidden: bool,
        capture: Arc<Mutex<Capture>>,
    }

    impl MacCursor {
        pub fn new() -> Self {
            let capture = Arc::new(Mutex::new(Capture::default()));
            listeners().lock().unwrap_or_else(PoisonError::into_inner).push(Arc::downgrade(&capture));
            on_main(install_monitor);
            Self { engaged: false, want_hide: false, hidden: false, capture }
        }
    }

    impl Default for MacCursor {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Cursor for MacCursor {
        fn engage(&mut self, center: Option<(f64, f64)>) {
            if let Some((x, y)) = center {
                unsafe { CGWarpMouseCursorPosition(CGPoint { x, y }) };
            }
            let error = unsafe { CGAssociateMouseAndMouseCursorPosition(0) };
            if error != 0 {
                log::warn!("mouse_capture_unavailable: CGAssociateMouseAndMouseCursorPosition failed ({error})");
                return;
            }
            {
                let mut capture = self.capture.lock().unwrap_or_else(PoisonError::into_inner);
                capture.deltas.take(); // discard pre-capture movement
                capture.engaged = true;
            }
            self.engaged = true;
            if self.want_hide && !self.hidden {
                unsafe { CGDisplayHideCursor(0) }; // hide/show calls nest, so keep them balanced
                self.hidden = true;
            }
        }
        fn recenter(&mut self, (x, y): (f64, f64)) {
            if self.engaged {
                unsafe { CGWarpMouseCursorPosition(CGPoint { x, y }) };
            }
        }
        fn release(&mut self) {
            {
                let mut capture = self.capture.lock().unwrap_or_else(PoisonError::into_inner);
                capture.engaged = false;
                capture.deltas.take();
            }
            unsafe { CGAssociateMouseAndMouseCursorPosition(1) };
            if self.hidden {
                unsafe { CGDisplayShowCursor(0) };
                self.hidden = false;
            }
            self.engaged = false;
        }
        fn set_hide(&mut self, hide: bool) {
            self.want_hide = hide;
            if !hide && self.hidden {
                unsafe { CGDisplayShowCursor(0) };
                self.hidden = false;
            } else if hide && self.engaged && !self.hidden {
                unsafe { CGDisplayHideCursor(0) };
                self.hidden = true;
            }
        }
        fn delta(&mut self) -> (f64, f64) {
            let (dx, dy, _) = self.sample();
            (dx, dy)
        }
        fn sample(&mut self) -> (f64, f64, Option<Instant>) {
            self.capture.lock().unwrap_or_else(PoisonError::into_inner).deltas.take()
        }
    }

    impl Drop for MacCursor {
        fn drop(&mut self) {
            self.release();
            let listener = Arc::downgrade(&self.capture);
            on_main(move |_mtm| {
                let mut listeners = listeners().lock().unwrap_or_else(PoisonError::into_inner);
                listeners.retain(|l| !l.ptr_eq(&listener) && l.strong_count() > 0);
                if listeners.is_empty() {
                    MONITOR.with(|m| {
                        if let Some(token) = m.borrow_mut().take() {
                            unsafe { NSEvent::removeMonitor(&token) };
                        }
                    });
                }
            });
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use objc2::rc::autoreleasepool;
        use objc2_core_graphics::{CGEvent, CGEventField, CGEventType, CGMouseButton};

        #[test]
        fn stationary_native_events_still_accumulate_relative_motion() {
            autoreleasepool(|_| {
                let capture = Arc::new(Mutex::new(Capture { engaged: true, deltas: MouseDeltas::default() }));
                listeners().lock().unwrap().push(Arc::downgrade(&capture));
                let at = Instant::now();
                let mut location = None;
                for (dx, dy) in [(7, -3), (2, 8)] {
                    // Construct only: never post an event, warp, or disassociate the user's real mouse.
                    let cg = CGEvent::new_mouse_event(
                        None,
                        CGEventType::MouseMoved,
                        Default::default(),
                        CGMouseButton::Left,
                    )
                    .expect("construct native event");
                    CGEvent::set_integer_value_field(Some(&cg), CGEventField::MouseEventDeltaX, dx);
                    CGEvent::set_integer_value_field(Some(&cg), CGEventField::MouseEventDeltaY, dy);
                    let event = NSEvent::eventWithCGEvent(&cg).expect("bridge native event");
                    if let Some(previous) = location {
                        assert_eq!(event.locationInWindow(), previous);
                    }
                    location = Some(event.locationInWindow());
                    record_motion(&event, at);
                }
                assert_eq!(capture.lock().unwrap().deltas.take(), (9.0, 5.0, Some(at)));
                drop(capture);
                listeners().lock().unwrap().retain(|listener| listener.strong_count() > 0);
            });
        }
    }
}
