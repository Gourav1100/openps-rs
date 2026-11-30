//! Window-local capture, with no global event tap or Accessibility permission. Mouse movement is accumulated
//! by an observing AppKit monitor and consumed once by the independent input thread; it never replaces
//! earlier unsampled deltas. Capture timestamps start at the native/DOM callback, not at the hardware.
//! Host windows must accept mouse-moved events (Tao enables this when creating the NSWindow). Motion
//! uses event deltas, not absolute cursor coordinates, so it remains relative while CoreGraphics
//! disassociates the cursor. Monitor setup/teardown run on the main thread without blocking the input
//! thread; unavailable capture is logged as a warning.

pub mod cursor;
pub mod domkeys;
pub mod hub;
pub mod platform;
pub mod runner;

pub use cursor::{Cursor, NullCursor};
pub use hub::{InputHub, Msg};
pub use platform::{HubPlatform, Output};
pub use runner::{InputRunner, RunnerConfig};
