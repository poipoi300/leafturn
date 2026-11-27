use serde::{Deserialize, Serialize};

use super::video::{BitmapCue, ColourOutput, ColourTarget, MediaDetails};
use crate::scene::{SceneBounds, SceneTick};
use crate::types::ProviderError;
use crate::wire::Confinement;

/// Which media library a worker drives. The host picks it at start.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BackendKind {
    /// Generated frames and tones; no codec library. Tests and baselines.
    Synthetic,
    /// libavformat, libavcodec, libswscale and libswresample, driven directly.
    Ffmpeg,
    /// A GStreamer pipeline ending in `appsink`s.
    Gstreamer,
    /// libmpv's software render API.
    Mpv,
    /// An offscreen glTF scene. Frames arrive only in answer to [`StreamHost::Tick`].
    Scene,
}

/// What a track carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrackKind {
    /// Pictures.
    Video,
    /// Sound.
    Audio,
    /// Text cues; the host paints them.
    Subtitle,
}

/// One selectable stream of the container.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackInfo {
    /// What the track carries.
    pub kind: TrackKind,
    /// Stable within the session, unique across kinds.
    pub id: u32,
    /// Codec name as the backend reports it.
    pub codec: String,
    /// BCP 47 or ISO 639 tag from the container.
    pub language: Option<String>,
    /// Title from the container.
    pub title: Option<String>,
    /// The container marks it as the default of its kind.
    pub default: bool,
}

/// What `Open` learned about the source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaInfo {
    /// Container name as the backend reports it.
    pub container: String,
    /// Length of the media, when the container says.
    pub duration_us: Option<i64>,
    /// Coded picture width of the default video track, 0 without video.
    pub width: u32,
    /// Coded picture height of the default video track, 0 without video.
    pub height: u32,
    /// Nominal frame rate times 1000, 0 when unknown or without video.
    pub frame_rate_milli: u32,
    /// Whether `Seek` can land anywhere.
    pub seekable: bool,
    /// Every track, in container order.
    pub tracks: Vec<TrackInfo>,
}

/// Interleaved signed 16-bit little-endian samples; the only format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioFormat {
    /// Frames per second.
    pub sample_rate: u32,
    /// Interleaved channels.
    pub channels: u16,
}

impl AudioFormat {
    /// Bytes in one sample frame (all channels).
    #[must_use]
    pub const fn bytes_per_frame(self) -> u32 {
        2 * self.channels as u32
    }
}

/// Which side's time the stream follows.
///
/// The contract is [`ClockMaster::Host`]: the host plays the audio the worker
/// decodes and decides when each frame shows. A library that insists on
/// playing its own audio, such as libmpv, can only be run with
/// [`ClockMaster::Worker`]: the worker then reports its playback position and
/// the host follows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClockMaster {
    /// The host's clock, driven by the audio device it plays the ring to.
    #[default]
    Host,
    /// The worker's playback position, sent as [`StreamWorker::Clock`].
    Worker,
}

/// What the host asks of a bound stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamCaps {
    /// Frames fit inside this box; the worker scales down and keeps aspect.
    pub max_width: u32,
    /// See `max_width`.
    pub max_height: u32,
    /// The host shows at most this many frames per second; 0 means no cap.
    /// A worker may skip decoding frames it would be asked to drop.
    pub max_fps: u32,
    /// Audio the host will play, or `None` to mute (the worker skips audio).
    pub audio: Option<AudioFormat>,
    /// How much audio the worker may write ahead of the host's consumption.
    pub audio_lead_ms: u32,
    /// Who keeps time. With [`ClockMaster::Worker`] the worker plays any
    /// audio itself and `audio` must be `None`.
    pub clock: ClockMaster,
}

/// How a seek lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeekMode {
    /// The first frame is the one that covers the target time.
    Exact,
    /// The first frame may be the keyframe before the target.
    Keyframe,
}

/// Host-to-worker messages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamHost {
    /// First message.
    Hello {
        /// The host's [`super::STREAM_PROTOCOL`].
        protocol: u16,
        /// The backend the worker must drive.
        backend: BackendKind,
    },
    /// Names the source; carries one descriptor, read positionally.
    Open {
        /// First byte of the media in the descriptor.
        offset: u64,
        /// Bytes of media from `offset`.
        len: u64,
        /// The source's file name, for container detection only.
        name_hint: Option<String>,
    },
    /// Carries the frame arena and the PCM ring descriptors, in that order.
    Bind(StreamCaps),
    /// Starts or resumes decoding ahead of the host's clock.
    Play,
    /// Stops decoding ahead; frames already queued stay valid.
    Pause,
    /// Flushes and restarts at `pts_us` under a new generation.
    Seek {
        /// Strictly greater than every earlier generation.
        generation: u32,
        /// Target media time.
        pts_us: i64,
        /// How the first frame is chosen.
        mode: SeekMode,
    },
    /// Playback speed times 1000, in
    /// [`MIN_RATE_MILLI`](super::MIN_RATE_MILLI)`..=`[`MAX_RATE_MILLI`](super::MAX_RATE_MILLI).
    /// Audio decoded from the next restart on is time-stretched to it with
    /// its pitch kept; the host restarts at the current position so no PCM
    /// at the old rate stays queued.
    SetRate {
        /// 1000 is normal speed.
        milli: u32,
    },
    /// Selects a track of the track's kind; `None` turns the kind off.
    /// Restarts the stream like a seek to the current position.
    SelectTrack {
        /// Strictly greater than every earlier generation.
        generation: u32,
        /// Kind to change.
        kind: TrackKind,
        /// Track id, or `None` to disable the kind.
        id: Option<u32>,
        /// Where decoding restarts.
        pts_us: i64,
    },
    /// The host is done with `slot`; the worker may write it again.
    Release {
        /// Arena slot.
        slot: u32,
    },
    /// Requests a [`StreamWorker::Stats`] reply.
    StatsRequest,
    /// Asks the worker to confine itself before it reads any media. Allowed
    /// only directly after `HelloAck`; answered with
    /// [`StreamWorker::Confined`].
    Confine,
    /// Asks for [`MediaDetails`] after a successful `Open`; answered with
    /// [`StreamWorker::Described`].
    Describe,
    /// Chooses what the BGRA pixels mean, after `Open` and before `Bind`;
    /// answered with [`StreamWorker::ColourSet`]. Without it a worker
    /// produces [`ColourTarget::default`].
    Colour(ColourTarget),
    /// Asks a scene worker for exactly one frame. Media workers reject it.
    Tick(SceneTick),
    /// Answer to [`StreamWorker::GrantRequest`]. When `ok` is true, one
    /// read-only descriptor is attached.
    Grant {
        /// Whether the host had already granted the URI.
        ok: bool,
    },
}

/// The arena the worker may write, as `Bind` was answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoundInfo {
    /// Slots the worker owns at the start.
    pub slots: u32,
    /// Bytes between the rows of a frame in the arena.
    pub row_stride: u32,
}

/// Where a ready frame sits in the arena.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameMeta {
    /// The `Seek` or `SelectTrack` generation that produced it.
    pub generation: u32,
    /// Arena slot, owned by the host from now on.
    pub slot: u32,
    /// Presentation time.
    pub pts_us: i64,
    /// How long the frame stays, when the backend knows.
    pub duration_us: i64,
    /// Picture width in pixels, within the bound box.
    pub width: u32,
    /// Picture height in pixels, within the bound box.
    pub height: u32,
}

/// Counters a worker keeps for the host's diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamStats {
    /// Pictures decoded.
    pub decoded: u64,
    /// Pictures the backend discarded before delivery.
    pub skipped: u64,
    /// Frames sent with `FrameReady`.
    pub delivered: u64,
    /// Times the worker waited for a free slot.
    pub slot_waits: u64,
}

/// Worker-to-host messages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamWorker {
    /// Reply to `Hello`.
    HelloAck {
        /// The worker's protocol.
        protocol: u16,
        /// The backend it drives.
        backend: BackendKind,
        /// The library's own version string.
        library: String,
    },
    /// Reply to `Open`.
    Opened(Result<MediaInfo, ProviderError>),
    /// Reply to `Bind`.
    Bound(Result<BoundInfo, ProviderError>),
    /// A decoded frame in a slot the host now owns.
    FrameReady(FrameMeta),
    /// The worker flushed for `generation`: nothing older follows.
    Flushed {
        /// The generation of the seek or track change.
        generation: u32,
    },
    /// A text cue.
    Subtitle {
        /// The generation that produced it.
        generation: u32,
        /// First media time shown.
        start_us: i64,
        /// Media time it disappears.
        end_us: i64,
        /// Plain text, markup removed.
        text: String,
    },
    /// The worker's playback position, for [`ClockMaster::Worker`] streams.
    Clock {
        /// The generation the position belongs to.
        generation: u32,
        /// Media time being heard now.
        media_us: i64,
    },
    /// No more audio will come for `generation`: its audio track ended, or
    /// the seek landed past the end of it. The host then lets the clock run on
    /// host time through the rest of the video instead of waiting for PCM.
    AudioEnded {
        /// The generation whose audio ended.
        generation: u32,
    },
    /// The last frame and the last audio of `generation` have been sent.
    Ended {
        /// The generation that ended.
        generation: u32,
    },
    /// An error the stream cannot continue after.
    Failed(ProviderError),
    /// Reply to `StatsRequest`.
    Stats(StreamStats),
    /// FFmpeg finished seeking the demuxer and resetting every decoder.
    FlushComplete {
        /// The generation whose obsolete packets and codec state were cleared.
        generation: u32,
    },
    /// Video backpressure can prevent the demuxer from finding more PCM for
    /// an audio track of unknown length. Run on host time until PCM arrives.
    AudioGap {
        /// The generation allowed to advance without PCM.
        generation: u32,
    },
    /// Reply to `Confine`: the mechanisms in force. A backend that loads
    /// plugins from disk cannot be confined and reports none.
    Confined(Confinement),
    /// Reply to `Describe`.
    Described(Result<MediaDetails, ProviderError>),
    /// Reply to `Colour`.
    ColourSet(Result<ColourOutput, ProviderError>),
    /// A bitmap subtitle event.
    BitmapSubtitle(BitmapCue),
    /// Asks for an external scene buffer the host already decided to allow.
    GrantRequest {
        /// Normalised relative URI.
        uri: String,
    },
    /// Bounds reported by a scene worker before `Opened`.
    SceneMeta(SceneBounds),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{HEADER_BYTES, decode, encode};

    fn round_trip<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(
        message: &T,
    ) {
        let frame = encode(message).unwrap();
        assert_eq!(&decode::<T>(&frame[HEADER_BYTES..]).unwrap(), message);
    }

    #[test]
    fn every_stream_message_round_trips() {
        round_trip(&StreamHost::Hello {
            protocol: crate::stream::STREAM_PROTOCOL,
            backend: BackendKind::Mpv,
        });
        round_trip(&StreamHost::Open {
            offset: 7,
            len: 9,
            name_hint: Some("a.mkv".into()),
        });
        round_trip(&StreamHost::Bind(StreamCaps {
            max_width: 1920,
            max_height: 1080,
            max_fps: 60,
            audio: Some(AudioFormat {
                sample_rate: 48_000,
                channels: 2,
            }),
            audio_lead_ms: 500,
            clock: ClockMaster::Worker,
        }));
        round_trip(&StreamHost::Seek {
            generation: 3,
            pts_us: -1,
            mode: SeekMode::Exact,
        });
        round_trip(&StreamHost::SelectTrack {
            generation: 4,
            kind: TrackKind::Audio,
            id: None,
            pts_us: 5,
        });
        round_trip(&StreamWorker::FrameReady(FrameMeta {
            generation: 1,
            slot: 2,
            pts_us: 33_333,
            duration_us: 33_333,
            width: 1920,
            height: 1080,
        }));
        round_trip(&StreamWorker::Subtitle {
            generation: 1,
            start_us: 0,
            end_us: 10,
            text: "日本語".into(),
        });
        round_trip(&StreamWorker::Opened(Err(ProviderError::Unsupported)));
        round_trip(&StreamWorker::AudioGap { generation: 7 });
        round_trip(&StreamWorker::FlushComplete { generation: 42 });
        round_trip(&StreamWorker::Stats(StreamStats::default()));
        round_trip(&StreamWorker::Clock {
            generation: 2,
            media_us: 77,
        });
        round_trip(&StreamWorker::AudioEnded { generation: 5 });
    }

    #[test]
    fn revision_four_messages_round_trip() {
        use crate::stream::{
            BitmapRect, ColourInfo, HdrMetadata, Orientation, SubtitleDetails, SubtitleForm,
            ToneMap, VideoDetails,
        };
        round_trip(&StreamHost::Confine);
        round_trip(&StreamHost::Describe);
        round_trip(&StreamHost::Colour(ColourTarget::Source));
        round_trip(&StreamHost::Colour(ColourTarget::Srgb(ToneMap::Hable)));
        round_trip(&StreamWorker::Confined(Confinement {
            no_new_privs: true,
            landlock_abi: 6,
            seccomp: true,
        }));
        round_trip(&StreamWorker::Described(Ok(MediaDetails {
            video: Some(VideoDetails {
                track: 0,
                coded_width: 1920,
                coded_height: 1080,
                sample_aspect: (1, 1),
                orientation: Orientation {
                    quarter_turns: 1,
                    mirrored: false,
                },
                display_width: 1080,
                display_height: 1920,
                colour: ColourInfo {
                    primaries: 9,
                    transfer: 16,
                    matrix: 9,
                    full_range: false,
                },
                hdr: Some(HdrMetadata {
                    mastering_max_nits: Some(1000),
                    mastering_min: Some(50),
                    max_cll: Some(800),
                    max_fall: None,
                }),
            }),
            subtitles: vec![SubtitleDetails {
                track: 3,
                form: SubtitleForm::Bitmap,
            }],
        })));
        round_trip(&StreamWorker::Described(Err(ProviderError::SessionExpired)));
        round_trip(&StreamWorker::ColourSet(Ok(ColourOutput {
            colour: ColourInfo::SRGB,
            tone_map: Some(ToneMap::Bt2390),
        })));
        round_trip(&StreamWorker::BitmapSubtitle(BitmapCue {
            generation: 2,
            start_us: 1_000_000,
            end_us: i64::MAX,
            canvas_width: 720,
            canvas_height: 480,
            rects: vec![BitmapRect {
                x: 10,
                y: 400,
                width: 2,
                height: 1,
                bgra: vec![1, 2, 3, 4, 5, 6, 7, 8],
            }],
        }));
    }

    #[test]
    fn scene_messages_follow_existing_stream_discriminants() {
        assert_eq!(encode(&BackendKind::Mpv).unwrap()[HEADER_BYTES], 3);
        assert_eq!(encode(&BackendKind::Scene).unwrap()[HEADER_BYTES], 4);
        assert_eq!(encode(&StreamHost::Confine).unwrap()[HEADER_BYTES], 10);
        assert_eq!(encode(&StreamHost::Describe).unwrap()[HEADER_BYTES], 11);
        let colour = StreamHost::Colour(ColourTarget::Source);
        assert_eq!(encode(&colour).unwrap()[HEADER_BYTES], 12);
        let tick = StreamHost::Tick(SceneTick::default());
        assert_eq!(encode(&tick).unwrap()[HEADER_BYTES], 13);
        round_trip(&tick);
        let grant = StreamHost::Grant { ok: false };
        assert_eq!(encode(&grant).unwrap()[HEADER_BYTES], 14);
        round_trip(&grant);

        let confined = StreamWorker::Confined(Confinement::default());
        assert_eq!(encode(&confined).unwrap()[HEADER_BYTES], 13);
        let described = StreamWorker::Described(Err(ProviderError::Unsupported));
        assert_eq!(encode(&described).unwrap()[HEADER_BYTES], 14);
        let colour_set = StreamWorker::ColourSet(Err(ProviderError::Unsupported));
        assert_eq!(encode(&colour_set).unwrap()[HEADER_BYTES], 15);
        let bitmap = StreamWorker::BitmapSubtitle(BitmapCue {
            generation: 0,
            start_us: 0,
            end_us: 1,
            canvas_width: 1,
            canvas_height: 1,
            rects: vec![],
        });
        assert_eq!(encode(&bitmap).unwrap()[HEADER_BYTES], 16);
        let request = StreamWorker::GrantRequest {
            uri: "a.bin".into(),
        };
        assert_eq!(encode(&request).unwrap()[HEADER_BYTES], 17);
        round_trip(&request);
        let meta = StreamWorker::SceneMeta(SceneBounds::default());
        assert_eq!(encode(&meta).unwrap()[HEADER_BYTES], 18);
        round_trip(&meta);
    }

    #[test]
    fn a_stereo_sample_frame_is_four_bytes() {
        let format = AudioFormat {
            sample_rate: 48_000,
            channels: 2,
        };
        assert_eq!(format.bytes_per_frame(), 4);
    }
}
