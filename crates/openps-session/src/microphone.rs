use openps_stream::MicrophoneFrame;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Samples {
    closed: bool,
    pending: Option<(Instant, MicrophoneFrame)>,
}

#[derive(Default)]
struct State {
    supported: bool,
    epoch: u64,
    input: Option<Arc<Mutex<Samples>>>,
}

/// A session-local mailbox, bounded to the newest frame. An encoder never waits for network queues.
#[derive(Default)]
pub(crate) struct Slot(Mutex<State>);

pub struct MicrophoneInput(Arc<Mutex<Samples>>);

impl MicrophoneInput {
    pub fn send(&self, frame: MicrophoneFrame) -> bool {
        // A busy writer drops this sample. Captured audio must not block behind a socket send.
        match self.0.try_lock() {
            Ok(mut state) if !state.closed => {
                state.pending = Some((Instant::now(), frame));
                true
            }
            Err(std::sync::TryLockError::WouldBlock) => true,
            _ => false,
        }
    }

    pub fn stop(&self) -> bool {
        let Ok(mut samples) = self.0.lock() else { return false };
        samples.pending = None;
        !std::mem::replace(&mut samples.closed, true)
    }
}

impl Drop for MicrophoneInput {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Slot {
    pub(crate) fn set_supported(&self, supported: bool) {
        if let Ok(mut state) = self.0.lock() {
            state.supported = supported;
        }
    }

    pub(crate) fn disable(&self) {
        if let Ok(mut state) = self.0.lock() {
            state.supported = false;
            if let Some(input) = state.input.take() {
                if let Ok(mut samples) = input.lock() {
                    samples.closed = true;
                    samples.pending = None;
                }
            }
        }
    }

    pub(crate) fn supported(&self) -> bool {
        self.0.lock().is_ok_and(|state| state.supported)
    }

    pub(crate) fn open(&self) -> Option<MicrophoneInput> {
        let mut state = self.0.lock().ok()?;
        if !state.supported || state.input.as_ref().is_some_and(|input| input.lock().is_ok_and(|s| !s.closed)) {
            return None;
        }
        let samples = Arc::new(Mutex::new(Samples::default()));
        state.input = Some(samples.clone());
        state.epoch = state.epoch.wrapping_add(1);
        Some(MicrophoneInput(samples))
    }

    pub(crate) fn consume<T>(&self, send: impl FnOnce(Option<u64>, Option<MicrophoneFrame>) -> T) -> T {
        // Retain the lock through the single send so mute can wait for the last in-flight send before returning.
        if let Ok(state) = self.0.lock() {
            if let Some(input) = &state.input {
                if let Ok(mut samples) = input.lock() {
                    if !samples.closed {
                        let frame = samples.pending.take().filter(|(at, _)| at.elapsed() <= Duration::from_millis(60));
                        return send(Some(state.epoch), frame.map(|(_, f)| f));
                    }
                }
            }
        }
        send(None, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slot_is_bounded_and_mute_discards_the_previous_sessions_samples() {
        let slot = Slot::default();
        assert!(slot.open().is_none());
        slot.set_supported(true);
        let mic = slot.open().unwrap();
        assert!(slot.open().is_none());
        assert!(mic.send([1; 40]));
        assert!(mic.send([2; 40]));
        assert_eq!(slot.consume(|e, f| (e, f)), (Some(1), Some([2; 40])));
        assert!(mic.send([3; 40]));
        assert!(mic.stop());
        assert!(!mic.send([4; 40]));
        assert_eq!(slot.consume(|e, f| (e, f)), (None, None));
        let resumed = slot.open().unwrap();
        assert_eq!(slot.consume(|e, f| (e, f)), (Some(2), None));
        slot.disable();
        assert!(!resumed.send([5; 40]));
        assert!(slot.open().is_none());
    }
}
