//! A stand-in host for tests that run the backend inside the test process:
//! it owns the other end of the worker's socket, maps the same shared
//! memory, records every delivery and returns slots at once.

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lt_format_api::stream::{
    AudioFormat, FrameArena, FrameLayout, PcmChunk, PcmReader, PcmRing, SLOTS, StreamWorker,
    pattern,
};
use lt_format_api::transport::Channel;
use lt_source::{ByteSource, FileSource};

use crate::output::Output;

/// One frame the stand-in host received.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Got {
    pub generation: u32,
    pub pts_us: i64,
    pub counter: Option<u32>,
    pub width: u32,
    pub height: u32,
    pub alpha_opaque: bool,
}

/// Everything the stand-in host saw.
#[derive(Default)]
pub struct Seen {
    pub frames: Vec<Got>,
    pub flushed: Vec<u32>,
    pub ended: Vec<u32>,
    pub cues: Vec<(u32, i64, String)>,
    pub failure: Option<lt_format_api::ProviderError>,
}

pub const AUDIO: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 2,
};

/// Returns every slot the stand-in host kept. Each slot goes back once: the
/// list is drained under its lock.
fn release_held(output: &Output, held: &Mutex<Vec<u32>>) {
    let mut held = held.lock().unwrap_or_else(PoisonError::into_inner);
    for slot in held.drain(..) {
        output.release(slot).unwrap();
    }
}

pub struct Harness {
    pub output: Output,
    pub seen: Arc<Mutex<Seen>>,
    pub audio: Arc<Mutex<Vec<(PcmChunk, usize)>>>,
    /// While set, the host keeps frames instead of returning their slots.
    hold: Arc<std::sync::atomic::AtomicBool>,
    /// Slots the host keeps while `hold` is set.
    held: Arc<Mutex<Vec<u32>>>,
    reader: Option<JoinHandle<()>>,
    audio_pump: Option<JoinHandle<()>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Harness {
    /// A host for a stream bound in a `width` by `height` box, with audio.
    pub fn new(width: u32, height: u32, with_audio: bool) -> Self {
        let (worker_end, host_end) = UnixStream::pair().unwrap();
        let layout = FrameLayout::new(width, height, SLOTS).unwrap();
        let (fd, arena) = FrameArena::create(layout).unwrap();
        let host_arena = FrameArena::map(&fd, layout).unwrap();
        let (writer, ring) = if with_audio {
            let (_, ring) = PcmRing::create(AUDIO, 1 << 20).unwrap();
            (Some(ring.writer(400 * 48 * 4)), Some(ring))
        } else {
            (None, None)
        };
        let output = Output::new(Channel::new(worker_end), arena, writer, 0);
        // The harness has no Bind exchange to wait for.
        output.open_stream();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let hold_slots = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let held = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader = {
            let (seen, output, hold, held) = (
                Arc::clone(&seen),
                output.clone(),
                Arc::clone(&hold_slots),
                Arc::clone(&held),
            );
            std::thread::spawn(move || {
                let channel = Channel::new(host_end);
                while let Ok((message, _)) = channel.recv::<StreamWorker>(None) {
                    let mut state = seen.lock().unwrap_or_else(PoisonError::into_inner);
                    match message {
                        StreamWorker::FrameReady(meta) => {
                            // SAFETY: the worker delivered this slot and the
                            // test host releases it only after reading it.
                            let pixels =
                                unsafe { host_arena.frame(meta.slot, meta.width, meta.height) }
                                    .unwrap();
                            let stride = layout.row_stride() as usize;
                            let opaque = (0..meta.height as usize).step_by(7).all(|row| {
                                (0..meta.width as usize)
                                    .step_by(11)
                                    .all(|x| pixels[row * stride + x * 4 + 3] == 255)
                            });
                            state.frames.push(Got {
                                generation: meta.generation,
                                pts_us: meta.pts_us,
                                counter: pattern::frame_index(
                                    pixels,
                                    stride,
                                    meta.width,
                                    meta.height,
                                ),
                                width: meta.width,
                                height: meta.height,
                                alpha_opaque: opaque,
                            });
                            held.lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .push(meta.slot);
                        }
                        StreamWorker::Flushed { generation } => state.flushed.push(generation),
                        StreamWorker::Ended { generation } => state.ended.push(generation),
                        StreamWorker::Subtitle {
                            generation,
                            start_us,
                            text,
                            ..
                        } => state.cues.push((generation, start_us, text)),
                        StreamWorker::Failed(error) => state.failure = Some(error),
                        _ => {}
                    }
                    drop(state);
                    if !hold.load(std::sync::atomic::Ordering::Acquire) {
                        release_held(&output, &held);
                    }
                }
            })
        };
        let audio = Arc::new(Mutex::new(Vec::new()));
        let audio_pump = ring.map(|ring| {
            let (audio, stop) = (Arc::clone(&audio), Arc::clone(&stop));
            let mut reader: PcmReader = ring.reader();
            std::thread::spawn(move || {
                let mut pcm = Vec::new();
                while !stop.load(std::sync::atomic::Ordering::Acquire) {
                    match reader.read(&mut pcm).expect("the test ring is sound") {
                        Some(chunk) => audio
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push((chunk, pcm.len())),
                        None => std::thread::sleep(Duration::from_millis(2)),
                    }
                }
            })
        });
        Self {
            output,
            seen,
            audio,
            hold: hold_slots,
            held,
            reader: Some(reader),
            audio_pump,
            stop,
        }
    }

    /// Starts or stops the host keeping the slots of the frames it receives.
    /// Stopping returns every slot kept so far, so the worker does not wait for
    /// a message that only a free slot can make it send.
    pub fn hold_slots(&self, hold: bool) {
        self.hold.store(hold, std::sync::atomic::Ordering::Release);
        if !hold {
            release_held(&self.output, &self.held);
        }
    }

    pub fn wait_for(&self, what: &str, mut condition: impl FnMut(&Seen) -> bool) {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            {
                let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
                assert!(seen.failure.is_none(), "{what}: {:?}", seen.failure);
                if condition(&seen) {
                    return;
                }
            }
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn frames_of(&self, generation: u32) -> Vec<Got> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .frames
            .iter()
            .filter(|got| got.generation == generation)
            .cloned()
            .collect()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        self.output.shutdown();
        if let Some(pump) = self.audio_pump.take() {
            let _ = pump.join();
        }
        // The reader ends when the worker end of the socket closes with the
        // output.
        drop(self.reader.take());
    }
}

/// A byte source over a file.
pub fn file_source(path: &Path) -> Arc<dyn ByteSource> {
    Arc::new(FileSource::open(path).unwrap())
}
