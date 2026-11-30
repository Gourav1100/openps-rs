//! Session runtime: owns the network link and drives the sans-IO [`Handshake`] and [`Stream`] on a dedicated
//! thread, so the UI/render threads only exchange [`Command`]s and [`Notice`]s with it.
//!
//! ```text
//!   reader thread --Datagram--\
//!                              >-- one queue --> runner thread (Handshake, then Stream) --> Notice queue (bounded)
//!   Handle::send(Command) ----/
//! ```
//!
//! Design points:
//! * One inbound queue carries datagrams and commands, so the runner blocks in exactly one place and wakes
//!   on whichever comes first or on the next engine timer. No polling loop, no busy waiting.
//! * Media delivery is bounded. If the consumer falls behind, new video/audio is dropped and counted rather
//!   than buffering without limit, and a dropped video frame triggers an IDR request (the decoder lost a
//!   reference). Lifecycle notices (`Connected`, `Failed`, `Closed`) always get through.
//! * The link is abstract ([`link::Link`]), so the whole stack runs against an in-memory console in tests.
//! * Pad submissions wake the runner independently of rendering. Unsent stick-only states coalesce per pad;
//!   button, trigger and touch changes remain ordered. No polling rate or protocol timer is changed.
//! * [`Stats`] reports capture-to-socket p50/p95/p99 for states carrying [`ControllerState::captured_at`].
//!   Each update is sampled once, after its last feedback datagram is submitted; unchanged states,
//!   idle resends and locally dropped submissions are excluded. Coalesced samples use the oldest
//!   capture in the coalesced batch (a conservative bound), so retained button edges do not appear artificially young.

pub mod link;
mod microphone;
mod runner;
pub use microphone::MicrophoneInput;

use openps_input::state::ControllerState;
use openps_stream::{Event, StreamConfig};
use openps_takion::handshake::HandshakeConfig;
use openps_takion::proto::StreamInfoPayload;
use openps_takion::senkusha::{SenkushaConfig, SenkushaResult};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

pub use link::Link;

/// Requests from the application to the running session.
#[derive(Debug)]
pub enum Command {
    /// Newest state of a pad (from the Con2PC mapper or a physical controller).
    Pad { pad: usize, state: ControllerState },
    /// A pad joined (`true`) or left (`false`); retried until the console acknowledges.
    PadConnected { pad: usize, connected: bool },
    /// Motion data from a physical pad.
    Sensors { pad: usize, gyro: [f32; 3], accel: [f32; 3], orientation: [f32; 4] },
    /// Ask the console for a keyframe (decoder lost sync).
    RequestIdr,
    /// End the session cleanly.
    Disconnect,
}

/// What the session tells the application.
#[derive(Debug)]
pub enum Notice {
    /// The Senkusha network test finished (`None` if it failed; the stream then uses default values).
    NetworkTested(Option<NetworkInfo>),
    Handshaking {
        attempt: u32,
    },
    Connected {
        takion_version: i32,
        stream_info: Box<StreamInfoPayload>,
    },
    Event(Event),
    /// The session could not start or died. Terminal.
    Failed(String),
    /// The session ended (we disconnected, or the console did). Terminal.
    Closed(Option<String>),
}

impl Notice {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Notice::Failed(_) | Notice::Closed(_))
    }
}

/// What the pre-stream network test learned; the handshake configuration should use it (MTU for fragmentation and
/// the launch spec, RTT for the launch spec).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetworkInfo {
    pub rtt_ms: i32,
    pub mtu_in: i32,
    pub mtu_out: i32,
}

impl Default for NetworkInfo {
    /// Values used when no test ran or it failed (the app's defaults: maximum MTU, RTT unknown).
    fn default() -> Self {
        Self { rtt_ms: 0, mtu_in: 1454, mtu_out: 1454 }
    }
}

impl From<&SenkushaResult> for NetworkInfo {
    fn from(r: &SenkushaResult) -> Self {
        Self { rtt_ms: r.rtt_ms, mtu_in: r.mtu_in, mtu_out: r.mtu_out }
    }
}

/// The optional Senkusha test: its own link (UDP port 9297 of the console) and settings.
pub struct NetworkTest {
    pub link: Link,
    pub config: SenkushaConfig,
    /// Pause between the test and the handshake (the app waits 2.5 s so the console settles).
    pub settle_s: f64,
}

pub struct ConnectParams {
    /// Builds a fresh handshake configuration per attempt (keys and session ciphers are single-use). It receives
    /// the network test result, or the defaults if there was none.
    pub handshake: Box<dyn FnMut(&NetworkInfo) -> HandshakeConfig + Send>,
    /// Run the Senkusha network test first.
    pub network_test: Option<NetworkTest>,
    pub stream: StreamConfig,
    /// Whole-handshake attempts before giving up (the app uses 3).
    pub attempts: u32,
    /// Pause between attempts in seconds (the app uses 0.15).
    pub attempt_delay_s: f64,
    /// Seconds without any datagram before a connected session is declared dead.
    pub idle_timeout_s: f64,
    /// Capacity of the notice queue (the app buffers 120 video frames).
    pub notice_capacity: usize,
}

impl ConnectParams {
    pub fn new(handshake: impl FnMut(&NetworkInfo) -> HandshakeConfig + Send + 'static, stream: StreamConfig) -> Self {
        Self {
            handshake: Box::new(handshake),
            network_test: None,
            stream,
            attempts: 3,
            attempt_delay_s: 0.15,
            idle_timeout_s: 10.0,
            notice_capacity: 256,
        }
    }
}

/// Counters since the session started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub datagrams_in: u64,
    pub datagrams_out: u64,
    pub video_frames: u64,
    /// Video frames dropped because the application was not consuming notices fast enough.
    pub video_frames_dropped: u64,
    /// Audio/haptic/other events dropped for the same reason.
    pub other_events_dropped: u64,
    /// Inbound datagrams dropped because the runner was too far behind.
    pub datagrams_dropped: u64,
    /// Unsent stick-only states replaced by a newer state; digital/trigger/touch changes are never replaced.
    pub input_states_coalesced: u64,
    /// Timed input updates successfully submitted to the transport since session start.
    /// Untimed, unchanged, invalid-pad and failed/dropped sends are excluded.
    pub input_capture_to_send_samples: u64,
    /// Nearest-rank percentiles over the last 1024 timed updates, in microseconds (zero before any samples).
    /// Oldest capture in each coalesced batch to successful socket submission (a conservative bound).
    /// NOT console receipt or input-to-photon latency.
    pub input_capture_to_send_p50_us: u64,
    pub input_capture_to_send_p95_us: u64,
    pub input_capture_to_send_p99_us: u64,
}

type PendingPad = Arc<Mutex<Option<ControllerState>>>;

#[derive(Default)]
pub(crate) struct InputLatency {
    count: u64,
    recent: VecDeque<u64>,
}

impl InputLatency {
    pub(crate) fn record(&mut self, elapsed: Duration) {
        self.count += 1;
        if self.recent.len() == 1024 {
            self.recent.pop_front();
        }
        self.recent.push_back(elapsed.as_micros().min(u64::MAX as u128) as u64);
    }

    fn snapshot(&self) -> (u64, Vec<u64>) {
        (self.count, self.recent.iter().copied().collect())
    }
}

#[derive(Default)]
pub(crate) struct Shared {
    pub(crate) stop: AtomicBool,
    pub(crate) microphone: microphone::Slot,
    /// Notices queued but not yet taken by the application.
    pub(crate) queued: AtomicUsize,
    /// Datagrams/commands queued for the runner.
    pub(crate) inbound: AtomicUsize,
    pub(crate) datagrams_in: AtomicU64,
    pub(crate) datagrams_out: AtomicU64,
    pub(crate) video_frames: AtomicU64,
    pub(crate) video_frames_dropped: AtomicU64,
    pub(crate) other_events_dropped: AtomicU64,
    pub(crate) datagrams_dropped: AtomicU64,
    pending_pads: Mutex<[Option<PendingPad>; 4]>,
    pub(crate) input_states_coalesced: AtomicU64,
    pub(crate) input_latency: Mutex<InputLatency>,
}

pub(crate) enum Msg {
    Datagram(Vec<u8>),
    Cmd(Command),
    Pad(usize, PendingPad),
    LinkClosed(String),
}

/// Application-side end of a running session.
pub struct Handle {
    tx: Sender<Msg>,
    rx: Receiver<Notice>,
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

/// A cloneable, thread-safe way to send commands to a running session (the [`Handle`] itself owns the notice
/// queue and so is used from one thread).
#[derive(Clone)]
pub struct Commander {
    tx: Sender<Msg>,
    shared: Arc<Shared>,
}

impl Commander {
    pub fn send(&self, cmd: Command) {
        // Serialise producers with their wakeups; never replace a state the runner has already taken.
        let mut pending = self.shared.pending_pads.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let msg = match cmd {
            Command::Pad { pad, mut state } if pad < pending.len() => {
                if let Some(slot) = &pending[pad] {
                    let mut queued = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(previous) = queued.as_ref() {
                        if previous.buttons == state.buttons
                            && previous.l2 == state.l2
                            && previous.r2 == state.r2
                            && previous.touch == state.touch
                            && previous.touch2 == state.touch2
                        {
                            // A retained button edge may precede the newest stick sample.
                            state.captured_at = previous.captured_at.into_iter().chain(state.captured_at).min();
                            *queued = Some(state);
                            self.shared.input_states_coalesced.fetch_add(1, Ordering::Relaxed);
                            return;
                        }
                    }
                }
                let slot = Arc::new(Mutex::new(Some(state)));
                pending[pad] = Some(slot.clone());
                Msg::Pad(pad, slot)
            }
            cmd => {
                // A disconnect, presence change or sensor command is an ordering barrier.
                pending.fill(None);
                Msg::Cmd(cmd)
            }
        };
        self.shared.inbound.fetch_add(1, Ordering::Relaxed);
        if self.tx.send(msg).is_err() {
            self.shared.inbound.fetch_sub(1, Ordering::Relaxed); // runner already gone
            pending.fill(None);
        }
    }

    pub fn microphone_available(&self) -> bool {
        self.shared.microphone.supported()
    }

    pub fn open_microphone(&self) -> Option<MicrophoneInput> {
        self.shared.microphone.open()
    }

    pub fn set_pad(&self, pad: usize, state: ControllerState) {
        self.send(Command::Pad { pad, state });
    }

    pub fn request_idr(&self) {
        self.send(Command::RequestIdr);
    }

    pub fn disconnect(&self) {
        self.shared.microphone.disable();
        self.send(Command::Disconnect);
    }
}

impl Handle {
    /// A cloneable sender for commands, usable from any thread.
    pub fn commander(&self) -> Commander {
        Commander { tx: self.tx.clone(), shared: self.shared.clone() }
    }

    pub fn send(&self, cmd: Command) {
        self.commander().send(cmd);
    }

    pub fn set_pad(&self, pad: usize, state: ControllerState) {
        self.send(Command::Pad { pad, state });
    }

    pub fn request_idr(&self) {
        self.send(Command::RequestIdr);
    }

    pub fn disconnect(&self) {
        self.send(Command::Disconnect);
    }

    fn taken(&self, n: Notice) -> Notice {
        self.shared.queued.fetch_sub(1, Ordering::Relaxed);
        n
    }

    /// Next notice if one is ready.
    pub fn try_recv(&self) -> Option<Notice> {
        match self.rx.try_recv() {
            Ok(n) => Some(self.taken(n)),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
        }
    }

    /// Wait for the next notice. `None` on timeout or once the session thread has finished and the queue is empty.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<Notice> {
        match self.rx.recv_timeout(timeout) {
            Ok(n) => Some(self.taken(n)),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => None,
        }
    }

    pub fn stats(&self) -> Stats {
        let s = &self.shared;
        let (samples, mut recent) =
            s.input_latency.lock().unwrap_or_else(std::sync::PoisonError::into_inner).snapshot();
        recent.sort_unstable();
        let percentile = |p: usize| {
            if recent.is_empty() {
                0
            } else {
                recent[(recent.len() * p).div_ceil(100) - 1]
            }
        };
        Stats {
            datagrams_in: s.datagrams_in.load(Ordering::Relaxed),
            datagrams_out: s.datagrams_out.load(Ordering::Relaxed),
            video_frames: s.video_frames.load(Ordering::Relaxed),
            video_frames_dropped: s.video_frames_dropped.load(Ordering::Relaxed),
            other_events_dropped: s.other_events_dropped.load(Ordering::Relaxed),
            datagrams_dropped: s.datagrams_dropped.load(Ordering::Relaxed),
            input_states_coalesced: s.input_states_coalesced.load(Ordering::Relaxed),
            input_capture_to_send_samples: samples,
            input_capture_to_send_p50_us: percentile(50),
            input_capture_to_send_p95_us: percentile(95),
            input_capture_to_send_p99_us: percentile(99),
        }
    }

    /// True once any of the session's threads has exited. After the terminal notice that is normal; *without* one it
    /// means a thread died (a bug), so no further notices will ever arrive and the caller must not keep waiting.
    pub fn has_stopped(&self) -> bool {
        self.threads.iter().any(|t| t.is_finished())
    }

    /// Ask the session to end and wait for its threads (at most ~100 ms: the reader wakes on its poll interval).
    pub fn join(mut self) {
        self.disconnect();
        self.shared.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.shared.microphone.disable();
        // Best effort: end the session without blocking the caller. Threads exit on their own.
        // the runner decrements `inbound` for every message it takes, so account for this one
        self.shared.inbound.fetch_add(1, Ordering::Relaxed);
        if self.tx.send(Msg::Cmd(Command::Disconnect)).is_err() {
            self.shared.inbound.fetch_sub(1, Ordering::Relaxed);
        }
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

/// Start a session on `link`. Returns immediately; progress arrives as [`Notice`]s.
pub fn connect(link: Link, params: ConnectParams) -> Handle {
    runner::spawn(link, params)
}

#[cfg(test)]
mod input_queue_tests {
    use super::*;
    use openps_input::state::Button;
    use std::sync::mpsc::channel;

    #[test]
    fn queued_sticks_coalesce_but_press_and_release_are_barriers() {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared::default());
        let c = Commander { tx, shared: shared.clone() };
        let captured = std::time::Instant::now();
        let mut state = ControllerState { captured_at: Some(captured), ..Default::default() };
        for i in 0..100 {
            state.left_x = i as f64 / 100.0;
            c.set_pad(0, state.clone());
            state.captured_at = Some(std::time::Instant::now());
        }
        state.buttons.insert(Button::CROSS);
        c.set_pad(0, state.clone());
        state.buttons.clear();
        c.set_pad(0, state);
        let states: Vec<_> = rx
            .try_iter()
            .map(|m| {
                let Msg::Pad(pad, slot) = m else { panic!("expected pad") };
                assert_eq!(pad, 0);
                let state = slot.lock().unwrap().take().unwrap();
                state
            })
            .collect();
        assert_eq!(states.len(), 3, "one latest stick state, then both button edges");
        assert_eq!(states[0].left_x, 0.99);
        assert_eq!(states[0].captured_at, Some(captured));
        assert!(!states[0].buttons.contains(&Button::CROSS));
        assert!(states[1].buttons.contains(&Button::CROSS));
        assert!(!states[2].buttons.contains(&Button::CROSS));
        assert_eq!(shared.inbound.load(Ordering::Relaxed), 3);
        assert_eq!(shared.input_states_coalesced.load(Ordering::Relaxed), 99);
    }

    #[test]
    fn taken_states_and_non_pad_commands_cannot_be_coalesced_backwards() {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared::default());
        let c = Commander { tx, shared };
        c.set_pad(0, ControllerState::default());
        let Msg::Pad(_, slot) = rx.recv().unwrap() else { panic!("expected pad") };
        slot.lock().unwrap().take();
        c.set_pad(0, ControllerState::default());
        c.send(Command::PadConnected { pad: 0, connected: false });
        c.set_pad(0, ControllerState::default());
        assert_eq!(rx.try_iter().count(), 3, "consumption and control commands are barriers");
    }

    #[test]
    fn latency_percentiles_are_bounded_and_exposed_through_session_stats() {
        let (tx, _rx) = channel();
        let (_ntx, nrx) = channel();
        let shared = Arc::new(Shared::default());
        let h = Handle { tx, rx: nrx, shared: shared.clone(), threads: vec![] };
        assert_eq!(h.stats().input_capture_to_send_samples, 0);
        {
            let mut latency = shared.input_latency.lock().unwrap();
            for us in 1..=1100 {
                latency.record(Duration::from_micros(us));
            }
            assert_eq!(latency.recent.len(), 1024);
        }
        let stats = h.stats();
        assert_eq!(stats.input_capture_to_send_samples, 1100);
        assert_eq!(stats.input_capture_to_send_p50_us, 588);
        assert_eq!(stats.input_capture_to_send_p95_us, 1049);
        assert_eq!(stats.input_capture_to_send_p99_us, 1090);
    }
}
