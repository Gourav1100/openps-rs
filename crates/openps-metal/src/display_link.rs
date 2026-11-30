//! A scoped display-link delegate. Rendering runs on this thread's run loop, inside the callback.

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, ProtocolObject};
use objc2::{define_class, msg_send, AnyThread, DefinedClass};
use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSObject, NSObjectProtocol, NSRunLoop};
use objc2_quartz_core::{
    CAFrameRateRange, CAMetalDisplayLink, CAMetalDisplayLinkDelegate, CAMetalDisplayLinkUpdate, CAMetalLayer,
};
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

struct Callback {
    context: *mut c_void,
    invoke: unsafe fn(*mut c_void, &CAMetalDisplayLinkUpdate),
}

define_class!(
    #[unsafe(super(NSObject))]
    #[ivars = RefCell<Callback>]
    struct DisplayDelegate;

    unsafe impl NSObjectProtocol for DisplayDelegate {}

    unsafe impl CAMetalDisplayLinkDelegate for DisplayDelegate {
        #[unsafe(method(metalDisplayLink:needsUpdate:))]
        fn update(&self, _link: &CAMetalDisplayLink, update: &CAMetalDisplayLinkUpdate) {
            let callback = self.ivars().borrow_mut();
            // The context belongs to `drive`, whose scope outlives the delegate and its run-loop registration.
            unsafe { (callback.invoke)(callback.context, update) };
        }
    }
);

struct Registration {
    link: Retained<CAMetalDisplayLink>,
    _delegate: Retained<DisplayDelegate>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.link.invalidate();
        self.link.setDelegate(None);
    }
}

/// Returns false when unavailable (macOS before 14) or explicitly disabled for headless/tearing presentation.
pub fn drive(
    layer: &CAMetalLayer,
    stop: &AtomicBool,
    enabled: impl Fn() -> bool,
    mut render: impl FnMut(&CAMetalDisplayLinkUpdate),
) -> bool {
    if !enabled() || AnyClass::get(c"CAMetalDisplayLink").is_none() {
        return false;
    }
    unsafe fn invoke<F: FnMut(&CAMetalDisplayLinkUpdate)>(context: *mut c_void, update: &CAMetalDisplayLinkUpdate) {
        unsafe { (&mut *context.cast::<F>())(update) };
    }
    fn callback<F: FnMut(&CAMetalDisplayLinkUpdate)>(render: &mut F) -> Callback {
        Callback { context: std::ptr::from_mut(render).cast(), invoke: invoke::<F> }
    }
    let delegate = unsafe {
        let allocated = DisplayDelegate::alloc().set_ivars(RefCell::new(callback(&mut render)));
        let initialized: Retained<DisplayDelegate> = msg_send![super(allocated), init];
        initialized
    };
    let link = CAMetalDisplayLink::initWithMetalLayer(CAMetalDisplayLink::alloc(), layer);
    link.setPreferredFrameLatency(1.0);
    link.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    let run_loop = NSRunLoop::currentRunLoop();
    // Both registration and pumping are confined to the renderer thread.
    unsafe { link.addToRunLoop_forMode(&run_loop, NSDefaultRunLoopMode) };
    let registration = Registration { link, _delegate: delegate };
    let mut previous_hz = 0.0;
    while !stop.load(Ordering::Relaxed) && enabled() {
        let hz = crate::main_display_hz();
        let hz = if hz.is_finite() && hz >= 1.0 { hz } else { 60.0 } as f32;
        if hz != previous_hz {
            registration.link.setPreferredFrameRateRange(CAFrameRateRange {
                minimum: hz.min(30.0),
                maximum: hz,
                preferred: hz,
            });
            previous_hz = hz;
        }
        objc2::rc::autoreleasepool(|_| unsafe {
            run_loop.runMode_beforeDate(NSDefaultRunLoopMode, &NSDate::dateWithTimeIntervalSinceNow(0.05));
        });
    }
    drop(registration);
    true
}
