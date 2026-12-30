//! Glue between the stream's reassembled access units and the decoder: picks the codec from the stream header,
//! rebuilds on format changes, and turns decode trouble into rate-limited keyframe requests.

use crate::nal::{self, Codec, ParameterSets};
use crate::vt::{Decoder, Error, Frame, OutputFormat};
use openps_stream::video::Frame as AccessUnit;
use openps_takion::proto::StreamInfoPayload;
use std::time::{Duration, Instant};

/// Minimum spacing between keyframe requests; the console needs a moment to produce one and a flood of requests
/// makes it send several large IDRs back to back.
pub const KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_millis(500);

/// This many failed decodes in a row, with no picture in between, mean the decoder session itself is broken.
pub const REBUILD_AFTER: u32 = 3;

/// Counts decode failures that a keyframe request cannot fix.
#[derive(Default, Debug)]
pub struct FailureStreak(u32);

impl FailureStreak {
    /// A picture was shown.
    pub fn ok(&mut self) {
        self.0 = 0;
    }

    /// A decode failed. True when the session should be rebuilt (the streak then starts over).
    pub fn failed(&mut self, e: &Error) -> bool {
        if !matches!(e, Error::Decode(_) | Error::Session(_)) {
            return false; // waiting for a keyframe is the normal state after loss, an empty unit is harmless
        }
        self.0 += 1;
        if self.0 < REBUILD_AFTER {
            return false;
        }
        self.0 = 0;
        true
    }
}

#[derive(Default)]
pub struct Push {
    pub pictures: Vec<Frame>,
    /// The pipeline cannot show anything until the next keyframe; the caller should ask the console for one.
    pub request_keyframe: bool,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counters {
    pub decoded: u64,
    pub dropped: u64,
    pub keyframe_requests: u64,
}

pub struct Pipeline {
    decoder: Option<Decoder>,
    codec: Option<Codec>,
    last_request: Option<Instant>,
    request_interval: Duration,
    last_id: Option<u16>,
    output: OutputFormat,
    failures: FailureStreak,
    switch_profiles: bool,
    profiles: Vec<Option<Vec<u8>>>,
    active_profile: Option<u8>,
    pub counters: Counters,
}

impl Default for Pipeline {
    fn default() -> Self {
        Self::new()
    }
}

impl Pipeline {
    pub fn new() -> Self {
        Pipeline {
            decoder: None,
            codec: None,
            last_request: None,
            request_interval: if std::env::var_os("OPENPS_EXPERIMENTAL_FAST_IDR").is_some() {
                Duration::from_millis(200)
            } else {
                KEYFRAME_REQUEST_INTERVAL
            },
            last_id: None,
            output: OutputFormat::Native,
            failures: FailureStreak::default(),
            switch_profiles: std::env::var_os("OPENPS_EXPERIMENTAL_ADAPTIVE_PROFILE").is_some(),
            profiles: vec![],
            active_profile: None,
            counters: Counters::default(),
        }
    }

    /// What the decoder delivers (takes effect at the next `configure`).
    pub fn set_output(&mut self, output: OutputFormat) {
        self.output = output;
    }

    /// Use the advertised profile list in index order for a controlled console trial.
    pub fn set_profile_switching(&mut self, enabled: bool) {
        self.switch_profiles = enabled;
    }

    pub fn codec(&self) -> Option<Codec> {
        self.codec
    }

    /// Configure from the console's stream info. The first resolution entry carrying a header is used (the console
    /// lists the adaptive-quality variants with identical codec). Returns the codec found.
    pub fn configure(&mut self, info: &StreamInfoPayload) -> Result<Codec, Error> {
        if std::env::var_os("OPENPS_TRANSPORT_AUDIT").is_some() {
            for (slot, profile) in info.resolution.iter().enumerate() {
                log::info!(
                    "Takion audit profile: slot={slot}, size={:?}x{:?}, header_bytes={}",
                    profile.width,
                    profile.height,
                    profile.video_header.as_ref().map_or(0, Vec::len)
                );
            }
        }
        let (index, header) = info
            .resolution
            .iter()
            .enumerate()
            .find_map(|(index, r)| r.video_header.as_deref().filter(|h| !h.is_empty()).map(|h| (index, h)))
            .ok_or(Error::ParameterSets(-1))?;
        let codec = self.replace_decoder(header)?;
        self.profiles = if self.switch_profiles {
            info.resolution.iter().take(8).map(|r| r.video_header.clone()).collect()
        } else {
            vec![]
        };
        self.active_profile = u8::try_from(index).ok();
        Ok(codec)
    }

    pub fn configure_header(&mut self, header: &[u8]) -> Result<Codec, Error> {
        let codec = self.replace_decoder(header)?;
        self.profiles.clear();
        self.active_profile = None;
        Ok(codec)
    }

    fn replace_decoder(&mut self, header: &[u8]) -> Result<Codec, Error> {
        let codec = nal::detect_codec(header).ok_or(Error::ParameterSets(-2))?;
        let params = ParameterSets::from_annex_b(codec, header);
        self.decoder = Some(Decoder::new_with(codec, params, self.output)?);
        self.codec = Some(codec);
        self.last_id = None;
        Ok(codec)
    }

    pub fn push(&mut self, unit: &AccessUnit) -> Push {
        if !self.profiles.is_empty() && self.active_profile != Some(unit.adaptive_index) {
            // Delta pictures for a new profile cannot use the current profile's reference pictures.
            let header = self.profiles.get(usize::from(unit.adaptive_index)).and_then(|entry| entry.clone());
            let header = header
                .filter(|bytes| nal::detect_codec(bytes).is_some_and(|codec| nal::analyse(codec, &unit.data).keyframe));
            if header.as_deref().is_none_or(|header| self.replace_decoder(header).is_err()) {
                self.counters.dropped += 1;
                return Push { pictures: vec![], request_keyframe: self.keyframe_due() };
            }
            self.active_profile = Some(unit.adaptive_index);
            self.failures.ok();
        }
        let Some(dec) = self.decoder.as_mut() else {
            self.counters.dropped += 1;
            return Push::default();
        };
        // A gap in frame ids means the stream layer skipped a frame: a delta frame after it would reference a picture we
        // never decoded. VideoToolbox may decode that without complaint and show corruption, so do not even try.
        let gap = self.last_id.is_some_and(|last| unit.id != last.wrapping_add(1));
        self.last_id = Some(unit.id);
        if gap && !nal::analyse(dec.codec(), &unit.data).keyframe {
            dec.reset();
        }
        let r = dec.decode_unit(&unit.data, unit.id, i64::from(unit.id) * 1500);
        match r {
            Ok(pictures) => {
                if !pictures.is_empty() {
                    self.failures.ok();
                }
                self.counters.decoded += pictures.len() as u64;
                Push { pictures, request_keyframe: false }
            }
            Err(e) => {
                self.counters.dropped += 1;
                if matches!(e, Error::Decode(_)) {
                    dec.reset();
                }
                if self.failures.failed(&e) {
                    match dec.rebuild() {
                        Ok(()) => log::warn!(
                            "video decoder failed {REBUILD_AFTER} times in a row ({e:?}); rebuilt its session"
                        ),
                        Err(r) => {
                            log::error!("video decoder failed repeatedly ({e:?}) and could not be rebuilt: {r:?}")
                        }
                    }
                }
                // `Empty` is harmless (a unit without pictures); everything else means we are blind until an IDR.
                let want = !matches!(e, Error::Empty) && self.keyframe_due();
                Push { pictures: vec![], request_keyframe: want }
            }
        }
    }

    /// Tell the pipeline frames were lost upstream (the stream reported a gap): wait for a keyframe.
    pub fn on_loss(&mut self) -> bool {
        if let Some(d) = self.decoder.as_mut() {
            d.reset();
        }
        self.keyframe_due()
    }

    fn keyframe_due(&mut self) -> bool {
        let now = Instant::now();
        if self.last_request.is_some_and(|t| now.duration_since(t) < self.request_interval) {
            return false;
        }
        self.last_request = Some(now);
        self.counters.keyframe_requests += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_failed_decodes_in_a_row_ask_for_a_rebuild_and_then_start_over() {
        let mut s = FailureStreak::default();
        assert!(!s.failed(&Error::Decode(-1)));
        assert!(!s.failed(&Error::Decode(-1)));
        assert!(s.failed(&Error::Session(-1)), "a dead session counts like a failed decode");
        assert!(!s.failed(&Error::Decode(-1)), "the streak starts over after a rebuild");
    }

    #[test]
    fn a_picture_in_between_clears_the_streak() {
        let mut s = FailureStreak::default();
        s.failed(&Error::Decode(-1));
        s.failed(&Error::Decode(-1));
        s.ok();
        assert!(!s.failed(&Error::Decode(-1)));
        assert!(!s.failed(&Error::Decode(-1)));
        assert!(s.failed(&Error::Decode(-1)));
    }

    #[test]
    fn waiting_for_a_keyframe_or_an_empty_unit_is_not_a_failure() {
        let mut s = FailureStreak::default();
        for _ in 0..10 {
            assert!(!s.failed(&Error::NeedKeyframe));
            assert!(!s.failed(&Error::Empty));
        }
        s.failed(&Error::Decode(-1));
        s.failed(&Error::Decode(-1));
        assert!(!s.failed(&Error::NeedKeyframe), "and it does not clear a streak either");
        assert!(s.failed(&Error::Decode(-1)));
    }
}
