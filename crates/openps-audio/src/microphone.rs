//! Native capture and constant-size Opus encoding for the advertised microphone format.
use crate::ffi::*;
use openps_core::control::Microphone;
use openps_stream::{MicrophoneFrame, MICROPHONE_FRAME_BYTES};
use opus::{Application, Bitrate, Channels, Encoder};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const RATE: u32 = 48_000;
const SAMPLES: usize = 480;
type Pcm = [i16; SAMPLES];

fn encoder() -> Result<Encoder, opus::Error> {
    let mut encoder = Encoder::new(RATE, Channels::Mono, Application::LowDelay)?;
    encoder.set_vbr(false)?;
    encoder.set_bitrate(Bitrate::Bits((MICROPHONE_FRAME_BYTES * 8 * RATE as usize / SAMPLES) as i32))?;
    Ok(encoder)
}

fn encode(encoder: &mut Encoder, pcm: &Pcm) -> Result<MicrophoneFrame, String> {
    let mut frame = [0; MICROPHONE_FRAME_BYTES];
    let len = encoder.encode(pcm, &mut frame).map_err(|e| format!("Microphone encoding failed: {e}"))?;
    if len != frame.len() {
        return Err("The Opus encoder returned an incompatible microphone packet.".into());
    }
    Ok(frame)
}

struct PcmProducer {
    pending: Pcm,
    len: usize,
    tx: SyncSender<(Instant, Pcm)>,
}

impl PcmProducer {
    fn push(&mut self, mut samples: &[i16]) {
        while !samples.is_empty() {
            let copy = samples.len().min(SAMPLES - self.len);
            self.pending[self.len..self.len + copy].copy_from_slice(&samples[..copy]);
            self.len += copy;
            samples = &samples[copy..];
            if self.len == SAMPLES {
                let _ = self.tx.try_send((Instant::now(), self.pending));
                self.len = 0;
            }
        }
    }
}

struct Callback {
    producer: Mutex<PcmProducer>,
    stop: Arc<AtomicBool>,
}

extern "C" fn input(
    user: *mut c_void,
    queue: AudioQueueRef,
    buffer: AudioQueueBufferRef,
    _: *const c_void,
    _: u32,
    _: *const AudioStreamPacketDescription,
) {
    // SAFETY: AudioQueue owns the buffer and holds user until synchronous disposal.
    let callback = unsafe { &*user.cast::<Callback>() };
    if callback.stop.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: The input format is signed, packed i16 and AudioQueue owns aligned sample storage.
    unsafe {
        let buffer_ref = &*buffer;
        let n = buffer_ref.mAudioDataByteSize.min(buffer_ref.mAudioDataBytesCapacity) as usize / 2;
        if n != 0 && n <= SAMPLES && !buffer_ref.mAudioData.is_null() {
            if let Ok(mut producer) = callback.producer.try_lock() {
                producer.push(std::slice::from_raw_parts(buffer_ref.mAudioData.cast::<i16>(), n));
            }
        }
        AudioQueueEnqueueBuffer(queue, buffer, 0, ptr::null());
    }
}

pub struct Capture {
    queue: AudioQueueRef,
    microphone: Arc<Microphone>,
    callback: Option<Box<Callback>>,
    worker: Option<JoinHandle<()>>,
}

// SAFETY: Capture owns the queue. AudioQueue can be stopped and synchronously disposed from any
// thread other than its callback. The callback state is synchronized and outlives disposal.
unsafe impl Send for Capture {}

fn check(status: OSStatus, action: &str) -> Result<(), String> {
    if status == 0 {
        Ok(())
    } else {
        Err(format!("Could not {action} (AudioQueue {status})."))
    }
}

impl Capture {
    pub fn start(microphone: Microphone, on_failure: impl FnOnce(String) + Send + 'static) -> Result<Self, String> {
        let mut encoder = encoder().map_err(|e| format!("Could not configure microphone Opus: {e}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = sync_channel(2);
        let state =
            Callback { producer: Mutex::new(PcmProducer { pending: [0; SAMPLES], len: 0, tx }), stop: stop.clone() };
        let microphone = Arc::new(microphone);
        let mut capture = Self {
            queue: ptr::null_mut(),
            microphone: microphone.clone(),
            callback: Some(Box::new(state)),
            worker: None,
        };
        let format = AudioStreamBasicDescription {
            mSampleRate: f64::from(RATE),
            mFormatID: FORMAT_LPCM,
            mFormatFlags: PCM_S16_FLAGS,
            mBytesPerPacket: 2,
            mFramesPerPacket: 1,
            mBytesPerFrame: 2,
            mChannelsPerFrame: 1,
            mBitsPerChannel: 16,
            ..Default::default()
        };
        let user = capture.callback.as_deref_mut().expect("callback is owned") as *mut Callback;
        // SAFETY: The input format, output pointer and callback user data are valid. Buffers are
        // allocated and reclaimed by the queue.
        unsafe {
            check(
                AudioQueueNewInput(&format, input, user.cast(), ptr::null(), ptr::null(), 0, &mut capture.queue),
                "open the default microphone",
            )?;
            for _ in 0..3 {
                let mut buffer = ptr::null_mut();
                check(
                    AudioQueueAllocateBuffer(capture.queue, (SAMPLES * 2) as u32, &mut buffer),
                    "allocate a microphone buffer",
                )?;
                check(AudioQueueEnqueueBuffer(capture.queue, buffer, 0, ptr::null()), "queue a microphone buffer")?;
            }
            check(AudioQueueStart(capture.queue, ptr::null()), "start the microphone")?;
        }
        capture.worker = Some(
            thread::Builder::new()
                .name("openps-microphone".into())
                .spawn(move || {
                    // Reinitialize the timeout after every successful input buffer. Losing the device is
                    // treated as a fault, and the UI must explicitly start a new capture.
                    let error = loop {
                        let Ok((at, pcm)) = rx.recv_timeout(Duration::from_secs(2)) else {
                            break "The microphone stopped supplying audio.".into();
                        };
                        if stop.load(Ordering::Acquire) {
                            break String::new();
                        }
                        if at.elapsed() > Duration::from_millis(40) {
                            continue;
                        }
                        match encode(&mut encoder, &pcm) {
                            Ok(frame) => {
                                if !microphone.send(frame) {
                                    break "The session stopped accepting microphone audio.".into();
                                }
                            }
                            Err(e) => break e,
                        }
                    };
                    microphone.stop();
                    if !stop.swap(true, Ordering::AcqRel) {
                        on_failure(error);
                    }
                })
                .map_err(|e| format!("Could not start the microphone encoder: {e}"))?,
        );
        Ok(capture)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Some(callback) = self.callback.as_ref() {
            callback.stop.store(true, Ordering::Release);
        }
        self.microphone.stop();
        // SAFETY: synchronous stop and disposal return ownership of the callback storage.
        if !self.queue.is_null() {
            unsafe {
                AudioQueueStop(self.queue, 1);
                AudioQueueDispose(self.queue, 1);
            }
        }
        self.callback.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_encoder_produces_exactly_one_decodable_unit_in_silence_and_speech_like_audio() {
        let mut encoder = encoder().unwrap();
        let mut decoder = opus::Decoder::new(RATE, Channels::Mono).unwrap();
        let mut decoded = [0; SAMPLES];
        let tone = std::array::from_fn(|i| ((i as f32 * 0.06).sin() * 12000.0) as i16);
        for pcm in [[0; SAMPLES], tone, tone] {
            let frame = encode(&mut encoder, &pcm).unwrap();
            assert_eq!(decoder.decode(&frame, &mut decoded, false).unwrap(), SAMPLES);
        }
        assert!(decoded.iter().any(|sample| *sample != 0));
    }

    #[test]
    fn native_buffer_fragments_form_bounded_ten_millisecond_frames() {
        let (tx, rx) = sync_channel(1);
        let mut producer = PcmProducer { pending: [0; SAMPLES], len: 0, tx };
        producer.push(&[1; 100]);
        assert!(rx.try_recv().is_err());
        producer.push(&[2; 380]);
        producer.push(&[3; 480]); // the encoder is busy
        let (_, frame) = rx.try_recv().unwrap();
        assert_eq!(&frame[..100], &[1; 100]);
        assert_eq!(&frame[100..], &[2; 380]);
        assert!(rx.try_recv().is_err());
    }
}
