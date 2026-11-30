//! Mouse capture. While mapping is live the cursor is frozen in place and hidden, and the mouse is read as relative
//! movement. Native adapters accumulate motion events between samples, without requiring global input permission.

use std::time::Instant;

/// Relative events add together; sampling consumes the sum and its earliest capture timestamp.
#[derive(Default)]
pub struct MouseDeltas {
    dx: f64,
    dy: f64,
    captured_at: Option<Instant>,
}

impl MouseDeltas {
    pub fn push(&mut self, dx: f64, dy: f64, at: Instant) {
        let finite = |v: f64| if v.is_finite() { v } else { 0.0 };
        let (dx, dy) = (finite(dx), finite(dy));
        if dx != 0.0 || dy != 0.0 {
            self.captured_at = Some(self.captured_at.map_or(at, |old| old.min(at)));
            self.dx = (self.dx + dx).clamp(-f64::MAX, f64::MAX);
            self.dy = (self.dy + dy).clamp(-f64::MAX, f64::MAX);
        }
    }

    pub fn take(&mut self) -> (f64, f64, Option<Instant>) {
        let old = std::mem::take(self);
        (old.dx, old.dy, old.captured_at)
    }
}

/// Everything is released again by `release()` and by `Drop`: a frozen, invisible cursor is the worst possible failure.
pub trait Cursor: Send {
    fn engage(&mut self, center: Option<(f64, f64)>);
    fn recenter(&mut self, _center: (f64, f64)) {}
    fn release(&mut self);
    fn set_hide(&mut self, hide: bool);
    /// Mouse movement since the previous call.
    fn delta(&mut self) -> (f64, f64);
    /// Capture time of the earliest movement in this sample, when the backend knows it.
    fn sample(&mut self) -> (f64, f64, Option<std::time::Instant>) {
        let at = std::time::Instant::now();
        let (dx, dy) = self.delta();
        (dx, dy, (dx != 0.0 || dy != 0.0).then_some(at))
    }
}

/// No real cursor (tests, other platforms).
#[derive(Default)]
pub struct NullCursor;
impl Cursor for NullCursor {
    fn engage(&mut self, _: Option<(f64, f64)>) {}
    fn release(&mut self) {}
    fn set_hide(&mut self, _: bool) {}
    fn delta(&mut self) -> (f64, f64) {
        (0.0, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movement_accumulates_and_is_consumed_once_with_the_oldest_capture() {
        let mut d = MouseDeltas::default();
        let first = Instant::now();
        d.push(4.0, -3.0, first);
        d.push(2.0, 7.0, Instant::now());
        d.push(f64::NAN, f64::INFINITY, Instant::now());
        assert_eq!(d.take(), (6.0, 4.0, Some(first)));
        assert_eq!(d.take(), (0.0, 0.0, None));
    }
}
