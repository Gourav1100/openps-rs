use crate::link::{Link, PacketSink, PacketSource};
use crate::{Command, ConnectParams, Handle, Msg, NetworkInfo, NetworkTest, Notice, Shared};
use openps_input::trace;
use openps_stream::{Event, Stream};
use openps_takion::handshake::{Handshake, Session};
use openps_takion::senkusha::{Senkusha, State as SenkushaState};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Engine timers (retries 66/150 ms, history 100 ms, congestion 1 s) need a tick at least this often.
const TICK: Duration = Duration::from_millis(10);
/// The reader wakes this often to notice a stop request.
const READER_POLL: Duration = Duration::from_millis(100);
/// Notice-queue slots kept free for lifecycle notices so media can never starve them.
const LIFECYCLE_HEADROOM: usize = 8;
/// If the runner is this far behind, inbound datagrams are dropped (the console's FEC/IDR path recovers).
const MAX_INBOUND_BACKLOG: usize = 8192;

pub(crate) fn spawn(link: Link, params: ConnectParams) -> Handle {
    let shared = Arc::new(Shared::default());
    let (tx, rx) = channel::<Msg>();
    let (ntx, nrx) = sync_channel::<Notice>(params.notice_capacity.max(LIFECYCLE_HEADROOM + 1));
    let Link { sink, source } = link;

    let reader = {
        let (tx, shared) = (tx.clone(), shared.clone());
        std::thread::Builder::new()
            .name("openps-reader".into())
            .spawn(move || reader_loop(source, tx, shared))
            .expect("spawn reader")
    };
    let runner = {
        let shared = shared.clone();
        let capacity = params.notice_capacity.max(LIFECYCLE_HEADROOM + 1);
        std::thread::Builder::new()
            .name("openps-session".into())
            .spawn(move || {
                let mut r = Runner {
                    sink,
                    rx,
                    out: Emitter { tx: ntx, shared: shared.clone(), capacity },
                    shared,
                    start: Instant::now(),
                };
                r.run(params);
            })
            .expect("spawn runner")
    };
    Handle { tx, rx: nrx, shared, threads: vec![reader, runner] }
}

fn reader_loop(mut source: Box<dyn PacketSource>, tx: Sender<Msg>, shared: Arc<Shared>) {
    while !shared.stop.load(Ordering::Relaxed) {
        match source.recv(READER_POLL) {
            Ok(Some(d)) => {
                if shared.inbound.load(Ordering::Relaxed) >= MAX_INBOUND_BACKLOG {
                    shared.datagrams_dropped.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                shared.inbound.fetch_add(1, Ordering::Relaxed);
                if tx.send(Msg::Datagram(d)).is_err() {
                    return; // runner gone
                }
            }
            Ok(None) => {}
            Err(e) => {
                let _ = tx.send(Msg::LinkClosed(e.to_string()));
                return;
            }
        }
    }
}

/// Delivers notices to the application without ever blocking on a slow consumer for media.
struct Emitter {
    tx: SyncSender<Notice>,
    shared: Arc<Shared>,
    capacity: usize,
}

impl Emitter {
    /// Lifecycle notices always get a slot (media leaves headroom). Returns false if the application is gone.
    fn lifecycle(&self, n: Notice) -> bool {
        self.shared.queued.fetch_add(1, Ordering::Relaxed);
        self.tx.send(n).is_ok()
    }

    /// Media: dropped (and counted) when the queue is nearly full. Returns false if the event was dropped.
    fn media(&self, e: Event) -> bool {
        let is_video = matches!(e, Event::Video(_));
        if self.shared.queued.load(Ordering::Relaxed) + LIFECYCLE_HEADROOM >= self.capacity {
            let counter = if is_video { &self.shared.video_frames_dropped } else { &self.shared.other_events_dropped };
            counter.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        self.shared.queued.fetch_add(1, Ordering::Relaxed);
        if self.tx.send(Notice::Event(e)).is_err() {
            self.shared.queued.fetch_sub(1, Ordering::Relaxed);
            return false;
        }
        if is_video {
            self.shared.video_frames.fetch_add(1, Ordering::Relaxed);
        }
        true
    }
}

struct Runner {
    sink: Box<dyn PacketSink>,
    rx: Receiver<Msg>,
    out: Emitter,
    shared: Arc<Shared>,
    start: Instant,
}

enum Exit {
    Closed(Option<String>),
    PeerClosed(Option<String>),
    Failed(String),
}

impl Runner {
    fn now(&self) -> f64 {
        self.start.elapsed().as_secs_f64()
    }

    fn send_all(&mut self, packets: impl Iterator<Item = Vec<u8>>) -> Result<(), String> {
        for p in packets {
            self.sink.send(&p).map_err(|e| format!("send failed: {e}"))?;
            self.shared.datagrams_out.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Next message, accounting for the inbound backlog counter.
    fn recv(&mut self, timeout: Duration) -> Result<Option<Msg>, ()> {
        match self.rx.recv_timeout(timeout) {
            Ok(m) => {
                if !matches!(m, Msg::LinkClosed(_)) {
                    self.shared.inbound.fetch_sub(1, Ordering::Relaxed);
                }
                Ok(Some(match m {
                    Msg::Pad(pad, slot) => {
                        let state = slot
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take()
                            .expect("each queued pad state is consumed once");
                        Msg::Cmd(Command::Pad { pad, state })
                    }
                    m => m,
                }))
            }
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(()),
        }
    }

    fn run(&mut self, mut params: ConnectParams) {
        let info = match params.network_test.take() {
            Some(nt) => match self.network_test(nt) {
                Ok(info) => info,
                Err(exit) => return self.finish(exit),
            },
            None => NetworkInfo::default(),
        };
        let exit = match self.handshake(&mut params, &info) {
            Ok(session) => self.stream(session, &params),
            Err(e) => e,
        };
        self.finish(exit);
    }

    fn finish(&mut self, exit: Exit) {
        match exit {
            Exit::Closed(reason) | Exit::PeerClosed(reason) => self.out.lifecycle(Notice::Closed(reason)),
            Exit::Failed(why) => self.out.lifecycle(Notice::Failed(why)),
        };
    }

    /// Did the application ask us to stop while we were busy on another link?
    fn stop_requested(&mut self) -> Option<Exit> {
        while let Ok(Some(m)) = self.recv(Duration::ZERO) {
            match m {
                Msg::Cmd(Command::Disconnect) => return Some(Exit::Closed(None)),
                Msg::LinkClosed(e) => return Some(Exit::Failed(format!("link closed: {e}"))),
                _ => {}
            }
        }
        None
    }

    // ---- network test ---------------------------------------------------------------------------------------------
    /// Run Senkusha on its own link. A failed test is not fatal: the defaults are used, as in the original.
    fn network_test(&mut self, mut nt: NetworkTest) -> Result<NetworkInfo, Exit> {
        let seed =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(1);
        let mut x = seed | 1;
        let mut test = Senkusha::new(nt.config.clone(), move || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        });
        let mut link_ok = true;
        while matches!(test.state(), SenkushaState::Running) && link_ok {
            if let Some(exit) = self.stop_requested() {
                return Err(exit);
            }
            let now = self.now();
            test.handle_timeout(now);
            while let Some(p) = test.poll_transmit(now) {
                if nt.link.sink.send(&p).is_err() {
                    link_ok = false;
                }
            }
            if !matches!(test.state(), SenkushaState::Running) {
                break;
            }
            let wait = test.poll_timeout().map(|t| (t - self.now()).clamp(0.001, 0.05)).unwrap_or(0.05);
            match nt.link.source.recv(Duration::from_secs_f64(wait)) {
                Ok(Some(d)) => test.handle_datagram(self.now(), &d),
                Ok(None) => {}
                Err(_) => link_ok = false,
            }
        }
        let info = test.result().map(NetworkInfo::from);
        if !self.out.lifecycle(Notice::NetworkTested(info)) {
            return Err(Exit::Closed(None));
        }
        // let the console settle, then discard anything left over from the test before the real handshake
        let until = self.now() + nt.settle_s;
        while self.now() < until {
            if let Some(exit) = self.stop_requested() {
                return Err(exit);
            }
            std::thread::sleep(Duration::from_secs_f64((until - self.now()).clamp(0.0, 0.02)));
        }
        for _ in 0..64 {
            if !matches!(nt.link.source.recv(Duration::from_millis(1)), Ok(Some(_))) {
                break;
            }
        }
        Ok(info.unwrap_or_default())
    }

    // ---- handshake ------------------------------------------------------------------------------------------
    fn handshake(&mut self, params: &mut ConnectParams, info: &NetworkInfo) -> Result<Session, Exit> {
        let attempts = params.attempts.max(1);
        let mut last_err = String::from("handshake failed");
        for attempt in 1..=attempts {
            if !self.out.lifecycle(Notice::Handshaking { attempt }) {
                return Err(Exit::Closed(None));
            }
            match self.handshake_once(Handshake::new((params.handshake)(info)))? {
                Ok(session) => return Ok(session),
                Err(why) => last_err = why,
            }
            if attempt < attempts {
                // pause between attempts, but stay responsive to a Disconnect
                let until = self.now() + params.attempt_delay_s;
                while self.now() < until {
                    let wait = Duration::from_secs_f64((until - self.now()).max(0.001));
                    match self.recv(wait) {
                        Ok(Some(Msg::Cmd(Command::Disconnect))) | Err(()) => return Err(Exit::Closed(None)),
                        Ok(Some(Msg::LinkClosed(e))) => return Err(Exit::Failed(format!("link closed: {e}"))),
                        _ => {}
                    }
                }
            }
        }
        Err(Exit::Failed(format!("could not connect after {attempts} attempts: {last_err}")))
    }

    /// One handshake attempt. Outer error = the session must end; inner error = this attempt failed.
    fn handshake_once(&mut self, mut hs: Handshake) -> Result<Result<Session, String>, Exit> {
        loop {
            let now = self.now();
            hs.handle_timeout(now);
            let mut pending = vec![];
            while let Some(p) = hs.poll_transmit(now) {
                pending.push(p);
            }
            if let Err(error) = self.send_all(pending.into_iter()) {
                self.disconnect_handshake(&mut hs);
                return Err(Exit::Failed(error));
            }
            if hs.is_complete() {
                return Ok(hs.into_session().ok_or_else(|| "handshake completed without a session".to_string()));
            }
            if let Some(why) = hs.failed() {
                let why = why.to_owned();
                self.disconnect_handshake(&mut hs);
                return Ok(Err(why));
            }
            let wait = hs.poll_timeout().map(|t| (t - self.now()).clamp(0.001, 0.25)).unwrap_or(0.05);
            match self.recv(Duration::from_secs_f64(wait)) {
                Ok(Some(Msg::Datagram(d))) => {
                    self.shared.datagrams_in.fetch_add(1, Ordering::Relaxed);
                    hs.handle_datagram(self.now(), &d);
                }
                Ok(Some(Msg::Cmd(Command::Disconnect))) | Err(()) => {
                    self.disconnect_handshake(&mut hs);
                    return Err(Exit::Closed(None));
                }
                Ok(Some(Msg::Cmd(_))) => {} // pad input before the stream exists is dropped
                Ok(Some(Msg::Pad(..))) => unreachable!("recv unwraps pad messages"),
                Ok(Some(Msg::LinkClosed(e))) => {
                    self.disconnect_handshake(&mut hs);
                    return Err(Exit::Failed(format!("link closed: {e}")));
                }
                Ok(None) => {}
            }
        }
    }

    fn disconnect_handshake(&mut self, hs: &mut Handshake) {
        if let Some(packet) = hs.disconnect_packet() {
            let _ = self.send_all(std::iter::once(packet));
        }
    }

    // ---- streaming -------------------------------------------------------------------------------------------
    fn stream(&mut self, session: Session, params: &ConnectParams) -> Exit {
        let version = session.takion_version;
        let info = Box::new(session.stream_info.clone());
        let mut stream = Stream::new(session, params.stream.clone());
        self.shared.microphone.set_supported(stream.microphone_supported());
        let exit = if self.out.lifecycle(Notice::Connected { takion_version: version, stream_info: info }) {
            self.stream_loop(&mut stream, params)
        } else {
            Exit::Closed(None)
        };
        self.shared.microphone.disable();
        if !matches!(exit, Exit::PeerClosed(_)) {
            stream.disconnect();
            let _ = self.flush(&mut stream);
        }
        exit
    }

    fn stream_loop(&mut self, stream: &mut Stream, params: &ConnectParams) -> Exit {
        let mut last_rx = self.now();
        let idle_s = sane_idle_timeout(params.idle_timeout_s);
        let mut need_idr = false;
        let mut mic_epoch = None;
        let mut next_mic = 0.0;
        loop {
            let now = self.now();
            if let Err(e) = self.flush(stream) {
                return Exit::Failed(e);
            }
            if now >= next_mic {
                next_mic = now + 0.010;
                let shared = self.shared.clone();
                let result = shared.microphone.consume(|epoch, frame| {
                    if mic_epoch != epoch {
                        stream.reset_microphone_history();
                        mic_epoch = epoch;
                    }
                    let Some(frame) = frame else { return Ok(true) };
                    let Some(packet) = stream.microphone_packet(frame) else { return Ok(false) };
                    self.send_all(std::iter::once(packet)).map(|()| true)
                });
                match result {
                    Ok(true) => {}
                    Ok(false) => self.shared.microphone.disable(),
                    Err(e) => return Exit::Failed(e),
                }
            }
            if now - last_rx > idle_s {
                return Exit::Failed(format!("console stopped responding for {idle_s:.0} s"));
            }
            match self.recv(TICK) {
                Ok(Some(Msg::Datagram(d))) => {
                    let now = self.now();
                    self.shared.datagrams_in.fetch_add(1, Ordering::Relaxed);
                    let events = stream.handle_datagram(now, &d);
                    if stream.last_datagram_active() {
                        last_rx = now;
                    }
                    for ev in events {
                        if let Event::Message(message) = &ev {
                            if let Some(disabled) =
                                message.connection_quality.as_ref().and_then(|q| q.disable_upstream_audio)
                            {
                                if disabled {
                                    self.shared.microphone.disable();
                                } else {
                                    self.shared.microphone.set_supported(stream.microphone_supported());
                                }
                            }
                        }
                        if let Event::Disconnected(reason) = &ev {
                            let reason = reason.clone();
                            self.out.media(ev);
                            let _ = self.flush(stream);
                            return Exit::PeerClosed(reason);
                        }
                        let is_video = matches!(ev, Event::Video(_));
                        if !self.out.media(ev) && is_video {
                            need_idr = true; // a dropped frame breaks the reference chain
                        }
                    }
                }
                Ok(Some(Msg::Cmd(cmd))) => {
                    let now = self.now();
                    match cmd {
                        Command::Pad { pad, state } => {
                            stream.update_pad(now, pad, &state);
                            if let Err(e) = self.flush_input(stream, state.captured_at) {
                                return Exit::Failed(e);
                            }
                        }
                        Command::PadConnected { pad, connected } => stream.set_pad_connected(now, pad, connected),
                        Command::Sensors { pad, gyro, accel, orientation } => {
                            stream.update_sensors(pad, gyro, accel, orientation)
                        }
                        Command::RequestIdr => stream.request_idr(now),
                        Command::Disconnect => return Exit::Closed(None),
                    }
                }
                Ok(Some(Msg::LinkClosed(e))) => return Exit::Failed(format!("link closed: {e}")),
                Ok(Some(Msg::Pad(..))) => unreachable!("recv unwraps pad messages"),
                Ok(None) => {}
                Err(()) => return Exit::Closed(None), // every handle dropped
            }
            let now = self.now();
            stream.tick(now);
            if std::mem::take(&mut need_idr) {
                stream.request_idr(now);
            }
        }
    }

    fn flush(&mut self, stream: &mut Stream) -> Result<(), String> {
        self.flush_input(stream, None)
    }

    fn flush_input(&mut self, stream: &mut Stream, captured_at: Option<Instant>) -> Result<(), String> {
        let t20 = stream.takion_version() >= 20;
        let packets: Vec<Vec<u8>> = std::iter::from_fn(|| stream.poll_transmit()).collect();
        let mut last_input_send = None;
        let mut input_dropped = false;
        for p in packets {
            let sent = self.sink.send_tracked(&p);
            if matches!(p.first().map(|b| b & 0x0F), Some(1 | 6)) {
                match &sent {
                    Ok(true) => last_input_send = Some(Instant::now()),
                    _ => input_dropped = true,
                }
            }
            if trace::enabled() {
                if let Some((seq, key_pos)) = history_ids(&p, t20) {
                    if stream.take_traced_history(seq) {
                        log::info!(
                            "input_trace t={} stage=udp_send kind=history seq={seq} key_pos={key_pos} len={} result={}",
                            trace::now_us(),
                            p.len(),
                            sent.as_ref().map_or_else(
                                |e| format!("error: {e}"),
                                |sent| if *sent { "handed_to_socket" } else { "dropped" }.to_string()
                            )
                        );
                    }
                }
            }
            sent.map_err(|e| format!("send failed: {e}"))?;
            self.shared.datagrams_out.fetch_add(1, Ordering::Relaxed);
        }
        if !input_dropped {
            if let Some(elapsed) =
                captured_at.zip(last_input_send).and_then(|(capture, sent)| sent.checked_duration_since(capture))
            {
                self.shared.input_latency.lock().unwrap_or_else(std::sync::PoisonError::into_inner).record(elapsed);
            }
        }
        Ok(())
    }
}

/// (sequence, keyPos) of a FEEDBACK_HISTORY packet (type 1), read from the offsets the stream writes them to.
fn history_ids(p: &[u8], t20: bool) -> Option<(u16, u32)> {
    let (seq_off, kp_off) = if t20 { (9, 12) } else { (1, 4) };
    if p.first().map(|b| b & 0x0F) != Some(1) || p.len() < kp_off + 4 {
        return None;
    }
    let seq = u16::from_be_bytes([p[seq_off], p[seq_off + 1]]);
    let key_pos = u32::from_be_bytes([p[kp_off], p[kp_off + 1], p[kp_off + 2], p[kp_off + 3]]);
    Some((seq, key_pos))
}

const MIN_IDLE_S: f64 = 0.1;

/// NaN means "default" (10 s); anything below 0.1 s (zero, negative) is raised to 0.1 s so a healthy session is
/// not failed on its first loop.
fn sane_idle_timeout(v: f64) -> f64 {
    if v.is_nan() {
        10.0
    } else {
        v.max(MIN_IDLE_S)
    }
}

#[cfg(test)]
mod history_id_tests {
    use super::history_ids;

    #[test]
    fn history_packets_are_identified_by_sequence_and_key_pos_in_both_layouts() {
        let mut legacy = vec![0u8; 12 + 3];
        legacy[0] = 1;
        legacy[1..3].copy_from_slice(&0x1234u16.to_be_bytes());
        legacy[4..8].copy_from_slice(&0xDEAD_BEEFu32.to_be_bytes());
        assert_eq!(history_ids(&legacy, false), Some((0x1234, 0xDEAD_BEEF)));

        let mut t20 = vec![0u8; 20 + 3];
        t20[0] = 1;
        t20[9..11].copy_from_slice(&0x4321u16.to_be_bytes());
        t20[12..16].copy_from_slice(&0x0102_0304u32.to_be_bytes());
        assert_eq!(history_ids(&t20, true), Some((0x4321, 0x0102_0304)));
    }

    #[test]
    fn only_history_packets_are_identified() {
        let mut state = vec![0u8; 40];
        state[0] = 6; // FEEDBACK (state), not history
        assert_eq!(history_ids(&state, true), None);
        assert_eq!(history_ids(&[1, 0, 0], false), None, "too short to hold a keyPos");
        assert_eq!(history_ids(&[], true), None);
    }
}

#[cfg(test)]
mod idle_tests {
    use super::sane_idle_timeout;

    #[test]
    fn idle_timeout_is_sanitised() {
        assert_eq!(sane_idle_timeout(f64::NAN), 10.0);
        assert_eq!(sane_idle_timeout(-5.0), 0.1);
        assert_eq!(sane_idle_timeout(0.0), 0.1);
        assert_eq!(sane_idle_timeout(7.0), 7.0);
    }
}
