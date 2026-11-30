//! Distinct scene-update rate, estimated on source time.
//!
//! Every decoded picture is observed (before any renderer drop or repeat suppression) with its transport id and a classification.
//! Source time comes from unwrapped transport ids at the qualified stream interval, so arrival bursts cannot raise the estimate.
//! The interval is inferred (the console is asked for a fixed rate and carries no render timestamp), and the estimate says so.
//!
//! What a video stream cannot tell: whether an identical picture means the game rendered nothing (a static scene may be rendered every
//! frame), or what happened to updates dropped before encoding. So this is an *estimated scene FPS* with a confidence and bounds, not a
//! measurement of the console's simulation rate.

use std::collections::VecDeque;

/// How a decoded picture compares with the pictures before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureClass {
    /// A new scene update.
    Distinct,
    /// A re-encoded copy of an earlier picture.
    Repeat,
    /// No confident answer (no sample, no reference, or a display-safety acceptance that is not classification evidence).
    Uncertain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CadenceState {
    /// Less than [`MIN_WINDOW_S`] of source time observed since the last reset.
    #[default]
    Measuring,
    /// A confident estimate from the current window.
    Estimated,
    /// Too few distinct updates to measure (a menu, a pause): the last confident estimate is reported with its age.
    Static,
    /// Loss or uncertain classifications cover too much of the window: only bounds are meaningful.
    Uncertain,
}

impl CadenceState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Measuring => "measuring",
            Self::Estimated => "estimated",
            Self::Static => "static",
            Self::Uncertain => "uncertain",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CadenceEstimate {
    pub state: CadenceState,
    /// Distinct updates per source second over the window (Estimated), or the last confident value (Static/Uncertain/Measuring).
    pub fps: f64,
    /// Bounds over the window: unknown pictures (lost or uncertain) counted as repeats (low) or as distinct (high).
    pub fps_low: f64,
    pub fps_high: f64,
    /// Share of the window's source frames that were observed and confidently classified.
    pub confidence: f64,
    /// Source seconds since `fps` was last confidently estimated (0 while Estimated).
    pub estimate_age_s: f64,
    /// Share of classified pictures in the window that were repeats.
    pub repeat_ratio: f64,
    /// Decoded pictures per wall-clock second (the received stream rate).
    pub decoded_fps: f64,
    /// Totals since the last reset.
    pub observed: u64,
    pub lost: u64,
    pub uncertain: u64,
    /// Out-of-order or repeated transport ids (retransmissions, reordering), never counted as pictures.
    pub stale_ids: u64,
    /// The rate over the last [`RISE_UPDATES`] distinct updates (on source time, within [`FAST_WINDOW_S`], nothing unknown between
    /// them) when it is above `fps`: a game that starts rendering again is followed within a few pictures.
    pub rising_fps: Option<f64>,
}

/// The displayed estimate needs this much source time...
pub const MIN_WINDOW_S: f64 = 1.0;
/// ...and keeps at most this much.
pub const WINDOW_S: f64 = 2.0;
/// The fast transition detector looks back at most this much source time...
pub const FAST_WINDOW_S: f64 = 0.5;
/// ...for this many distinct updates. Over 4 updates every common steady cadence (60/45/40/30/24/20 in 60) reads within 12 % of itself.
pub const RISE_UPDATES: usize = 4;
/// Below this share of confidently classified source frames the window gives bounds, not an estimate.
pub const MIN_CONFIDENCE: f64 = 0.9;
/// A window with fewer distinct updates per source second than this is static (nothing to measure), not a slow game.
pub const STATIC_FPS: f64 = 3.0;
/// A forward id jump larger than this is a new stream epoch (reconnect, encoder restart), not loss.
const EPOCH_JUMP: i64 = 600;

#[derive(Clone, Debug)]
pub struct CadenceEstimator {
    interval: f64,
    last: Option<(u16, i64)>,
    /// `(source index, class)`; lost source frames are entries with `None`.
    window: VecDeque<(i64, Option<PictureClass>)>,
    arrivals: VecDeque<f64>,
    observed: u64,
    lost: u64,
    uncertain: u64,
    stale_ids: u64,
    confident: Option<(f64, i64)>,
}

impl CadenceEstimator {
    /// `interval`: the qualified stream interval in seconds (inferred: the rate the console was asked for).
    pub fn new(interval: f64) -> Self {
        Self {
            interval: if interval.is_finite() && interval > 0.0 { interval } else { 1.0 / 60.0 },
            last: None,
            window: VecDeque::new(),
            arrivals: VecDeque::new(),
            observed: 0,
            lost: 0,
            uncertain: 0,
            stale_ids: 0,
            confident: None,
        }
    }

    /// New stream epoch: forget the window, keep nothing.
    pub fn reset(&mut self) {
        *self = Self::new(self.interval);
    }

    fn window_frames(&self, seconds: f64) -> i64 {
        (seconds / self.interval).round().max(1.0) as i64
    }

    /// Observe one decoded picture: its transport id, its classification and its arrival (wall seconds, monotonic).
    pub fn observe(&mut self, raw_id: u16, class: PictureClass, arrival: f64) {
        let index = match self.last {
            None => 0,
            Some((raw, index)) => {
                let step = i64::from(raw_id.wrapping_sub(raw) as i16);
                if step <= 0 {
                    self.stale_ids += 1;
                    return;
                }
                if step > EPOCH_JUMP {
                    self.reset();
                    0
                } else {
                    for missing in index + 1..index + step {
                        self.window.push_back((missing, None));
                        self.lost += 1;
                    }
                    index + step
                }
            }
        };
        self.last = Some((raw_id, index));
        self.observed += 1;
        self.uncertain += u64::from(class == PictureClass::Uncertain);
        self.window.push_back((index, Some(class)));
        let keep = self.window_frames(WINDOW_S);
        while self.window.front().is_some_and(|(i, _)| index - i >= keep) {
            self.window.pop_front();
        }
        self.arrivals.push_back(arrival);
        while self.arrivals.len() > 2 && self.arrivals.front().is_some_and(|t| arrival - t > WINDOW_S) {
            self.arrivals.pop_front();
        }
    }

    fn summarise(&self, frames: i64) -> Option<(f64, f64, f64, f64, f64)> {
        let (_, last) = self.last?;
        let tail: Vec<_> = self.window.iter().filter(|(i, _)| last - i < frames).collect();
        let span = tail.len();
        if span == 0 {
            return None;
        }
        let count = |c: PictureClass| tail.iter().filter(|(_, k)| *k == Some(c)).count() as f64;
        let (distinct, repeats) = (count(PictureClass::Distinct), count(PictureClass::Repeat));
        let unknown = span as f64 - distinct - repeats;
        let duration = span as f64 * self.interval;
        let confidence = (distinct + repeats) / span as f64;
        let repeat_ratio = if distinct + repeats > 0.0 { repeats / (distinct + repeats) } else { 0.0 };
        Some((distinct / duration, (distinct + unknown) / duration, confidence, repeat_ratio, duration))
    }

    /// The current estimate. Updates the remembered confident value, so call it once per reporting tick.
    pub fn estimate(&mut self) -> CadenceEstimate {
        let mut e = CadenceEstimate {
            observed: self.observed,
            lost: self.lost,
            uncertain: self.uncertain,
            stale_ids: self.stale_ids,
            ..Default::default()
        };
        if self.arrivals.len() >= 2 {
            let span = self.arrivals.back().unwrap() - self.arrivals.front().unwrap();
            if span > 0.0 {
                e.decoded_fps = (self.arrivals.len() - 1) as f64 / span;
            }
        }
        let last = self.last.map_or(0, |(_, i)| i);
        let age = |c: Option<(f64, i64)>| c.map_or(0.0, |(_, at)| (last - at) as f64 * self.interval);
        e.fps = self.confident.map_or(0.0, |(f, _)| f);
        e.estimate_age_s = age(self.confident);
        let Some((low, high, confidence, repeat_ratio, duration)) = self.summarise(self.window_frames(WINDOW_S)) else {
            return e;
        };
        (e.fps_low, e.fps_high, e.confidence, e.repeat_ratio) = (low, high, confidence, repeat_ratio);
        if duration + 1e-9 < MIN_WINDOW_S {
            return e;
        }
        e.state = if confidence < MIN_CONFIDENCE {
            CadenceState::Uncertain
        } else if high < STATIC_FPS {
            CadenceState::Static
        } else {
            CadenceState::Estimated
        };
        if e.state == CadenceState::Estimated {
            // the bounds are within the confidence margin of each other; the midpoint is the point estimate
            let fps = 0.5 * (low + high);
            self.confident = Some((fps, last));
            (e.fps, e.estimate_age_s) = (fps, 0.0);
        }
        e.rising_fps = self.rise().filter(|r| *r > e.fps);
        e
    }

    fn rise(&self) -> Option<f64> {
        let (_, last) = self.last?;
        let limit = self.window_frames(FAST_WINDOW_S);
        let mut distinct = Vec::with_capacity(RISE_UPDATES);
        for &(i, class) in self.window.iter().rev() {
            if last - i >= limit {
                return None;
            }
            match class {
                Some(PictureClass::Distinct) => distinct.push(i),
                Some(PictureClass::Repeat) => {}
                _ => return None,
            }
            if distinct.len() == RISE_UPDATES {
                let span = (distinct[0] - distinct[RISE_UPDATES - 1]) as f64 * self.interval;
                return Some((RISE_UPDATES - 1) as f64 / span);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PictureClass::*;

    const DT: f64 = 1.0 / 60.0;

    /// Feed `n` frames from id `start` following `pattern` (true = distinct), arriving at `arrive(i)`.
    fn feed(c: &mut CadenceEstimator, start: u16, n: usize, pattern: &[bool], arrive: impl Fn(usize) -> f64) {
        for i in 0..n {
            let class = if pattern[i % pattern.len()] { Distinct } else { Repeat };
            c.observe(start.wrapping_add(i as u16), class, arrive(i));
        }
    }

    #[test]
    fn common_cadences_are_estimated_on_source_time_within_one_fps() {
        // 60, 45 (3 of 4), 40 (2 of 3), 30 (1 of 2), 24 (2 of 5), 20 (1 of 3)
        let cases: [(&[bool], f64); 6] = [
            (&[true], 60.0),
            (&[true, true, true, false], 45.0),
            (&[true, true, false], 40.0),
            (&[true, false], 30.0),
            (&[true, false, true, false, false], 24.0),
            (&[true, false, false], 20.0),
        ];
        for (pattern, want) in cases {
            let mut c = CadenceEstimator::new(DT);
            feed(&mut c, 0, 180, pattern, |i| i as f64 * DT);
            let e = c.estimate();
            assert_eq!(e.state, CadenceState::Estimated, "{want}");
            assert!((e.fps - want).abs() <= 1.0, "{want}: {e:?}");
            assert_eq!(e.confidence, 1.0);
            // a steady cadence never looks like a rise, at any phase of its pattern
            for k in 0..pattern.len() {
                let mut c = CadenceEstimator::new(DT);
                feed(&mut c, 0, 180 + k, pattern, |i| i as f64 * DT);
                let e = c.estimate();
                assert!(e.rising_fps.is_none_or(|r| r < want * 1.2), "{want} phase {k}: {e:?}");
            }
        }
    }

    #[test]
    fn an_arrival_burst_cannot_fabricate_a_higher_rate() {
        let mut c = CadenceEstimator::new(DT);
        // 30-in-60, but every frame of the last half second arrives within a few milliseconds
        feed(&mut c, 0, 180, &[true, false], |i| if i < 150 { i as f64 * DT } else { 150.0 * DT + i as f64 * 1e-4 });
        let e = c.estimate();
        assert!((e.fps - 30.0).abs() <= 1.0, "{e:?}");
        assert_eq!(e.rising_fps, None, "{e:?}");
    }

    #[test]
    fn a_genuine_rise_is_detected_fast_and_on_source_time() {
        let mut c = CadenceEstimator::new(DT);
        feed(&mut c, 0, 120, &[true, false], |i| i as f64 * DT);
        feed(&mut c, 120, 4, &[true], |i| (120 + i) as f64 * DT); // four pictures: about 50 ms
        let e = c.estimate();
        assert!(e.rising_fps.is_some_and(|r| (r - 60.0).abs() <= 1.0), "{e:?}");
    }

    #[test]
    fn loss_lowers_confidence_and_reports_bounds_instead_of_a_correction() {
        let mut c = CadenceEstimator::new(DT);
        for i in 0..180u16 {
            if i % 5 == 4 {
                continue; // 20 % of the transport ids never arrive
            }
            c.observe(i, Distinct, f64::from(i) * DT);
        }
        let e = c.estimate();
        assert_eq!(e.state, CadenceState::Uncertain);
        assert!(e.confidence < 0.85 && e.lost >= 35, "{e:?}");
        assert!(e.fps_low < 50.0 && e.fps_high > 59.0, "{e:?}");
        assert_eq!(e.fps, 0.0, "no confident value was ever established");
    }

    #[test]
    fn uncertain_display_acceptances_are_not_distinct_evidence() {
        let mut c = CadenceEstimator::new(DT);
        for i in 0..120u16 {
            let class = if i % 4 == 0 { Distinct } else if i % 4 == 2 { Uncertain } else { Repeat };
            c.observe(i, class, f64::from(i) * DT);
        }
        let e = c.estimate();
        assert!((e.fps_low - 15.0).abs() <= 1.0 && (e.fps_high - 30.0).abs() <= 1.0, "{e:?}");
        assert_eq!(e.state, CadenceState::Uncertain);
        assert_eq!(e.uncertain, 30);
    }

    #[test]
    fn a_static_scene_keeps_the_last_confident_value_with_its_age() {
        let mut c = CadenceEstimator::new(DT);
        feed(&mut c, 0, 120, &[true, false], |i| i as f64 * DT);
        assert_eq!(c.estimate().state, CadenceState::Estimated);
        feed(&mut c, 120, 180, &[false], |i| (120 + i) as f64 * DT);
        let e = c.estimate();
        assert_eq!(e.state, CadenceState::Static);
        assert!((e.fps - 30.0).abs() <= 1.0, "{e:?}");
        assert!((e.estimate_age_s - 3.0).abs() < 0.05, "{e:?}");
    }

    #[test]
    fn ids_wrap_retransmissions_are_ignored_and_a_large_jump_is_a_new_epoch() {
        let mut c = CadenceEstimator::new(DT);
        feed(&mut c, 65500, 120, &[true], |i| i as f64 * DT);
        c.observe(65510, Distinct, 3.0); // a stale/retransmitted id
        let e = c.estimate();
        assert_eq!((e.lost, e.stale_ids, e.state), (0, 1, CadenceState::Estimated));
        c.observe(65500u16.wrapping_add(120 + 5000), Distinct, 3.1);
        let e = c.estimate();
        assert_eq!((e.observed, e.lost, e.state), (1, 0, CadenceState::Measuring));
    }

    #[test]
    fn the_received_rate_is_reported_on_wall_time_separately() {
        let mut c = CadenceEstimator::new(DT);
        feed(&mut c, 0, 90, &[true, false], |i| i as f64 * DT);
        let e = c.estimate();
        assert!((e.decoded_fps - 60.0).abs() < 0.5, "{e:?}");
        assert!((e.fps - 30.0).abs() <= 1.0);
    }
}
