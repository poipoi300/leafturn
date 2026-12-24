//! Worker wire frames, sink call scripts, hostile PCM rings and tile maths.
//!
//! The scripts are written in the order the harnesses read their input; the
//! comments name each field.

use lt_format_api::stream::{
    AudioFormat, BackendKind, BoundInfo, ClockMaster, FrameMeta, MediaInfo, STREAM_PROTOCOL,
    SeekMode, StreamCaps, StreamHost, StreamStats, StreamWorker, TrackInfo, TrackKind,
};
use lt_format_api::wire::{
    Confinement, HEADER_BYTES, HostMessage, PROTOCOL_VERSION, WorkerMessage, encode,
};
use lt_format_api::{
    AccessClass, AlphaMode, DecodeModes, DecodeRequest, DecodeTarget, Description, Entry,
    EntryKind, FrameShape, ListPage, MediaClass, PixelFormat, ProbeResult, ProviderError,
    ProviderInfo, Region,
};

use crate::seeds::{Bytes, Seeds};

fn frames<T: serde::Serialize>(messages: &[T]) -> Vec<u8> {
    messages
        .iter()
        .flat_map(|message| encode(message).expect("within the limit"))
        .collect()
}

/// A frame header announcing `length` bytes, at `version`.
fn header(length: u32, version: u16) -> Vec<u8> {
    Bytes::default().u32(length).u16(version).done()
}

fn description(orientation: u8) -> Description {
    Description {
        width: 640,
        height: 480,
        format: PixelFormat::Rgba8,
        alpha: AlphaMode::Straight,
        frames: Vec::new(),
        plays: lt_format_api::PlayCount::ONCE,
        page_count: 0,
        orientation,
        icc_profile: Some(vec![0; 16]),
        color: lt_format_api::ColorInfo::default(),
        modes: DecodeModes {
            full: true,
            scaled: true,
            region: true,
        },
        vector: false,
        peak_working_set: 1 << 20,
    }
}

fn entry(token: u64) -> Entry {
    Entry {
        token,
        raw_name: b"page01.png".to_vec(),
        encoding_hint: Some("utf-8".into()),
        kind: EntryKind::File,
        size: Some(1234),
        packed_size: Some(1000),
        access: AccessClass::Random,
    }
}

pub(crate) fn format(seeds: &mut Seeds<'_>) {
    let host = frames(&[
        HostMessage::Hello {
            protocol: PROTOCOL_VERSION,
            arena_bytes: 1 << 24,
            confine: true,
        },
        HostMessage::Probe {
            head: b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec(),
            name_hint: Some("page01.png".into()),
        },
        HostMessage::Open {
            session: 1,
            len: Some(4096),
        },
        HostMessage::Describe { session: 1 },
        HostMessage::Decode {
            session: 1,
            request: DecodeRequest {
                index: 0,
                target: DecodeTarget::Region(Region {
                    x: 0,
                    y: 0,
                    width: 64,
                    height: 64,
                }),
            },
        },
        HostMessage::SinkReply(Ok(())),
        HostMessage::SinkReply(Err(ProviderError::OutputRejected("stride".into()))),
        HostMessage::List {
            session: 1,
            cursor: 0,
            limit: 16,
        },
        HostMessage::ReadMember {
            session: 1,
            token: 3,
            max_bytes: 1 << 20,
        },
        HostMessage::Close { session: 1 },
    ]);
    seeds.accepted("host-session", host);
    let worker = frames(&[
        WorkerMessage::HelloAck {
            protocol: PROTOCOL_VERSION,
            info: ProviderInfo {
                id: "org.example.png".into(),
                version: "1.0.0".into(),
                media: vec![MediaClass::Still],
                extensions: vec!["png".into()],
            },
            confinement: Confinement {
                no_new_privs: true,
                landlock_abi: 4,
                seccomp: true,
            },
        },
        WorkerMessage::Probed(Ok(ProbeResult {
            score: 90,
            media: MediaClass::Still,
            access: AccessClass::Random,
        })),
        WorkerMessage::Opened(Ok(())),
        WorkerMessage::Described(Ok(description(6))),
        WorkerMessage::Reserve(FrameShape {
            width: 64,
            height: 64,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
        }),
        WorkerMessage::WriteRows {
            first_row: 0,
            bytes: 64 * 64 * 4,
        },
        WorkerMessage::Commit,
        WorkerMessage::Decoded(Ok(())),
        WorkerMessage::Listed(Ok(ListPage {
            entries: vec![entry(0), entry(1)],
            next: Some(2),
        })),
        WorkerMessage::MemberRead(Ok(1234)),
    ]);
    seeds.accepted("worker-session", worker);
    seeds.accepted(
        "worker-describes-orientation-9",
        frames(&[WorkerMessage::Described(Ok(description(9)))]),
    );
    seeds.accepted(
        "worker-listing-cursor-goes-back",
        frames(&[WorkerMessage::Listed(Ok(ListPage {
            entries: vec![entry(0); 40],
            next: Some(0),
        }))]),
    );
    seeds.accepted(
        "worker-reserves-u32-max-rgba16",
        frames(&[WorkerMessage::Reserve(FrameShape {
            width: u32::MAX,
            height: u32::MAX,
            format: PixelFormat::Rgba16,
            alpha: AlphaMode::Premultiplied,
        })]),
    );
    let close = encode(&HostMessage::Close { session: 7 }).unwrap();
    let mut oversized = header((4 << 20) + 1, PROTOCOL_VERSION);
    oversized.extend(&close);
    seeds.rejected("header-claims-4mib-and-one", oversized);
    let mut limit = header(4 << 20, PROTOCOL_VERSION);
    limit.extend([0; 32]);
    seeds.rejected("header-claims-4mib-sends-32-bytes", limit);
    let mut foreign = close.clone();
    foreign[4..HEADER_BYTES].copy_from_slice(&(PROTOCOL_VERSION + 1).to_le_bytes());
    seeds.rejected("foreign-protocol-version", foreign);
    seeds.rejected("header-cut-short", close[..3].to_vec());
    seeds.rejected("payload-cut-short", close[..close.len() - 1].to_vec());
    let mut tag = header(1, PROTOCOL_VERSION);
    tag.push(200);
    seeds.rejected("unknown-message-tag", tag);
    let mut trailing = header(
        u32::try_from(close.len() - HEADER_BYTES + 1).unwrap(),
        PROTOCOL_VERSION,
    );
    trailing.extend(&close[HEADER_BYTES..]);
    trailing.push(0);
    seeds.rejected("trailing-byte-in-payload", trailing);
    // `Close { session }` with the session as an overlong varint.
    let mut overlong = header(4, PROTOCOL_VERSION);
    overlong.extend([7, 0x87, 0x80, 0x00]);
    seeds.either("overlong-varint", overlong);
    let mut invalid = frames(&[HostMessage::Probe {
        head: vec![1, 2, 3],
        name_hint: Some("ab".into()),
    }]);
    let len = invalid.len();
    invalid[len - 1] = 0xFF;
    seeds.rejected("name-hint-not-utf8", invalid);
    // Past the 32 KiB the harness sends through a socket in one write.
    let head = frames(&[HostMessage::Probe {
        head: vec![0xAB; 40 << 10],
        name_hint: None,
    }]);
    seeds.accepted("probe-head-of-40-kib", head);
}

fn caps(width: u32, height: u32) -> StreamCaps {
    StreamCaps {
        max_width: width,
        max_height: height,
        max_fps: 60,
        audio: Some(AudioFormat {
            sample_rate: 48_000,
            channels: 2,
        }),
        audio_lead_ms: 500,
        clock: ClockMaster::Host,
    }
}

fn ready(slot: u32, width: u32, height: u32) -> StreamWorker {
    StreamWorker::FrameReady(FrameMeta {
        generation: 1,
        slot,
        pts_us: 33_333,
        duration_us: 33_333,
        width,
        height,
    })
}

pub(crate) fn stream(seeds: &mut Seeds<'_>) {
    let mut session = frames(&[
        StreamHost::Hello {
            protocol: STREAM_PROTOCOL,
            backend: BackendKind::Ffmpeg,
        },
        StreamHost::Open {
            offset: 0,
            len: 1 << 20,
            name_hint: Some("clip.mkv".into()),
        },
        StreamHost::Bind(caps(1920, 1080)),
        StreamHost::Play,
        StreamHost::Seek {
            generation: 1,
            pts_us: 5_000_000,
            mode: SeekMode::Exact,
        },
        StreamHost::SetRate { milli: 1500 },
        StreamHost::SelectTrack {
            generation: 2,
            kind: TrackKind::Subtitle,
            id: Some(3),
            pts_us: 0,
        },
        StreamHost::Release { slot: 1 },
        StreamHost::StatsRequest,
        StreamHost::Pause,
    ]);
    session.extend(frames(&[
        StreamWorker::HelloAck {
            protocol: STREAM_PROTOCOL,
            backend: BackendKind::Ffmpeg,
            library: "Lavf61.7.100".into(),
        },
        StreamWorker::Opened(Ok(MediaInfo {
            container: "matroska".into(),
            duration_us: Some(60_000_000),
            width: 1920,
            height: 1080,
            frame_rate_milli: 23_976,
            seekable: true,
            tracks: vec![TrackInfo {
                kind: TrackKind::Video,
                id: 0,
                codec: "h264".into(),
                language: Some("ja".into()),
                title: None,
                default: true,
            }],
        })),
        StreamWorker::Bound(Ok(BoundInfo {
            slots: 3,
            row_stride: 7680,
        })),
        ready(0, 1920, 1080),
        ready(2, 1, 1),
        StreamWorker::Flushed { generation: 1 },
        StreamWorker::Subtitle {
            generation: 2,
            start_us: 0,
            end_us: 2_000_000,
            text: "字幕".into(),
        },
        StreamWorker::Clock {
            generation: 2,
            media_us: 1_000,
        },
        StreamWorker::AudioEnded { generation: 2 },
        StreamWorker::AudioGap { generation: 2 },
        StreamWorker::FlushComplete { generation: 2 },
        StreamWorker::Stats(StreamStats {
            decoded: 10,
            skipped: 1,
            delivered: 9,
            slot_waits: 2,
        }),
        StreamWorker::Ended { generation: 2 },
        StreamWorker::Failed(ProviderError::Corrupt("bitstream".into())),
    ]));
    seeds.accepted("bound-session", session);
    seeds.accepted(
        "bind-box-u32-max",
        frames(&[StreamHost::Bind(caps(u32::MAX, u32::MAX))]),
    );
    let silent = StreamCaps {
        audio: None,
        ..caps(640, 360)
    };
    seeds.accepted("bind-without-audio", frames(&[StreamHost::Bind(silent)]));
    let subtitle = frames(&[StreamWorker::Subtitle {
        generation: 1,
        start_us: 0,
        end_us: 1,
        text: "字".repeat(14 << 10),
    }]);
    seeds.accepted("subtitle-of-42-kib", subtitle);
    let mut outside = frames(&[StreamHost::Bind(caps(64, 4))]);
    outside.extend(frames(&[
        ready(7, 64, 4),
        ready(0, 65, 4),
        ready(0, 64, 5),
        ready(1, 0, 4),
    ]));
    seeds.accepted("frames-outside-their-slot-or-box", outside);
    seeds.accepted(
        "seek-to-i64-min",
        frames(&[StreamHost::Seek {
            generation: u32::MAX,
            pts_us: i64::MIN,
            mode: SeekMode::Keyframe,
        }]),
    );
    let mut oversized = header(u32::MAX, PROTOCOL_VERSION);
    oversized.extend([0; 8]);
    seeds.rejected("header-claims-u32-max", oversized);
    let mut subtitle = frames(&[StreamWorker::Subtitle {
        generation: 1,
        start_us: 0,
        end_us: 1,
        text: "ab".into(),
    }]);
    let len = subtitle.len();
    subtitle[len - 1] = 0xC3;
    seeds.rejected("subtitle-not-utf8", subtitle);
}

/// The description, request and budget fields of a sink script.
fn contract(modes: u8, width: u32, height: u32, format: u8, target: &[u8], budget: u32) -> Bytes {
    Bytes::default()
        .u8(modes)
        .u32(width)
        .u32(height)
        .u8(format)
        // alpha, frame count, page count, orientation, index
        .raw(&[0, 0, 0, 0, 0])
        .raw(target)
        .u32(budget)
}

const RESERVE: [u8; 2] = [0, 5];
const COMMIT: u8 = 2;

/// A write of `rows` whole rows from `first`, no ragged tail.
fn write(first: u8, rows: u8) -> [u8; 5] {
    [1, 1, first, rows - 1, 1]
}

pub(crate) fn sink(seeds: &mut Seeds<'_>) {
    let full = |preview: &[u8]| contract(1, 4, 4, 0, &[0], 4096).raw(preview);
    seeds.accepted(
        "full-4x4-in-two-writes",
        full(&[0])
            .raw(&RESERVE)
            .raw(&write(0, 2))
            .raw(&write(2, 2))
            .u8(COMMIT)
            .done(),
    );
    seeds.accepted(
        "preview-of-a-4x4-frame",
        full(&Bytes::default().u8(1).u32(2).u32(3).u32(4096).done())
            .raw(&RESERVE)
            .raw(&write(0, 4))
            .u8(COMMIT)
            .done(),
    );
    let scaled = Bytes::default().u8(1).u32(4).done();
    seeds.accepted(
        "scaled-within-an-edge",
        contract(2, 8, 6, 2, &scaled, 4096)
            .u8(0)
            .raw(&RESERVE)
            .raw(&write(0, 4))
            .u8(COMMIT)
            .done(),
    );
    let region = Bytes::default().u8(2).u32(2).u32(2).u32(3).u32(2).done();
    seeds.accepted(
        "region-3x2-rgba16",
        contract(4, 10, 10, 3, &region, 4096)
            .u8(0)
            .raw(&RESERVE)
            .raw(&write(0, 2))
            .u8(COMMIT)
            .done(),
    );
    seeds.rejected(
        "ragged-row-write",
        full(&[0])
            .raw(&RESERVE)
            .raw(&[1, 1, 0, 3, 0, 127])
            .u8(COMMIT)
            .done(),
    );
    seeds.rejected(
        "rows-from-u32-max",
        full(&[0])
            .raw(&RESERVE)
            .raw(&[1, 0])
            .u32(u32::MAX)
            .raw(&[0, 1])
            .u8(COMMIT)
            .done(),
    );
    seeds.rejected(
        "reserve-twice",
        full(&[0]).raw(&RESERVE).raw(&RESERVE).u8(COMMIT).done(),
    );
    seeds.rejected(
        "commit-with-rows-missing",
        full(&[0]).raw(&RESERVE).raw(&write(1, 3)).u8(COMMIT).done(),
    );
    seeds.rejected(
        "write-before-reserve",
        full(&[0]).raw(&write(0, 4)).u8(COMMIT).done(),
    );
    seeds.rejected(
        "rgba16-frame-of-u32-max-square",
        contract(1, u32::MAX, u32::MAX, 3, &[0], 1 << 20)
            .u8(0)
            .raw(&RESERVE)
            .u8(COMMIT)
            .done(),
    );
    seeds.rejected(
        "reserve-with-another-format",
        full(&[0])
            .raw(&[0, 2, 1])
            .raw(&write(0, 4))
            .u8(COMMIT)
            .done(),
    );
}

const PCM_CAPACITY: u64 = 64 << 10;

/// A PCM script: mono, an optional poisoned read cursor, the whole ring as
/// the writer's fill limit.
fn ring(read: Option<u64>) -> Bytes {
    let start = Bytes::default().u8(0);
    match read {
        Some(cursor) => start.u8(1).u64(cursor),
        None => start.u8(0),
    }
    .u16(0)
}

/// The honest writer's record of `len` sample bytes.
fn record(script: Bytes, len: u16, generation: u32) -> Bytes {
    script.u8(0).u8(0x40).u16(len).u32(generation).u32(1000)
}

/// The worker writing 64 bytes into the data region at `at`.
fn scribble(script: Bytes, at: u64, bytes: &[u8]) -> Bytes {
    let mut block = bytes.to_vec();
    block.resize(64, 0);
    script.u8(2).u32(u32::try_from(at).unwrap()).raw(&block)
}

fn header_bytes(generation: u32, frames: u32) -> Vec<u8> {
    Bytes::default().u32(generation).u32(frames).u64(0).done()
}

const READ: u8 = 3;
const WRITE_CURSOR: u8 = 1;

pub(crate) fn pcm(seeds: &mut Seeds<'_>) {
    let three = (0..3).fold(ring(None), |script, i| record(script, 200, i));
    seeds.accepted(
        "three-records-read-back",
        three.u8(READ).u8(READ).u8(READ).u8(READ).done(),
    );
    let mut wrap = ring(None);
    for i in 0..24 {
        wrap = record(wrap, 4000, i).u8(READ);
    }
    seeds.accepted("records-wrap-through-a-pad", wrap.done());
    seeds.rejected(
        "write-cursor-misaligned",
        ring(None).u8(WRITE_CURSOR).u64(5).u8(READ).done(),
    );
    seeds.rejected(
        "write-cursor-runs-away",
        ring(None).u8(WRITE_CURSOR).u64(1 << 40).u8(READ).done(),
    );
    let lie = scribble(record(ring(None), 20, 1), 0, &header_bytes(1, 0xFFFF));
    seeds.rejected(
        "record-claims-more-frames-than-published",
        lie.u8(READ).done(),
    );
    let pad = scribble(ring(None), 0, &header_bytes(0, u32::MAX))
        .u8(WRITE_CURSOR)
        .u64(16);
    seeds.rejected("pad-with-no-record-after-it", pad.u8(READ).done());
    // A header 16 bytes before the end claiming 16 mono frames, all 48
    // bytes published: the samples would lie past the ring's end.
    let past = scribble(
        ring(Some(PCM_CAPACITY - 16)),
        PCM_CAPACITY - 16,
        &header_bytes(4, 16),
    )
    .u8(WRITE_CURSOR)
    .u64(PCM_CAPACITY + 32);
    seeds.rejected("record-runs-past-the-ring-end", past.u8(READ).done());
    // The read cursor 16 bytes below the top, a pad at the end of the ring
    // and a two-sample record at its start: reading carries the cursor past
    // `u64::MAX`.
    let top = u64::MAX - 15;
    let mut wrapped = header_bytes(9, 2);
    wrapped.extend([1, 2, 3, 4]);
    let script = scribble(
        ring(Some(top)),
        PCM_CAPACITY - 16,
        &header_bytes(0, u32::MAX),
    );
    let script = scribble(script, 0, &wrapped)
        .u8(WRITE_CURSOR)
        .u64(top.wrapping_add(16 + 32));
    seeds.accepted(
        "read-cursor-poisoned-below-u64-max",
        script.u8(READ).u8(READ).done(),
    );
    let end = PCM_CAPACITY - 4;
    let poisoned = ring(Some(end)).u8(WRITE_CURSOR).u64(end + 20);
    seeds.rejected("read-cursor-misaligned", poisoned.u8(READ).done());
    // The worker's writer on the same cursors: behind the read cursor, or
    // 4 bytes before the end, both corrupt; and both cursors 16 bytes below
    // the top, which the record pads past.
    let ahead = record(ring(Some(64)), 20, 1);
    seeds.rejected("writer-behind-the-read-cursor", ahead.u8(READ).done());
    let off = ring(Some(PCM_CAPACITY - 16))
        .u8(WRITE_CURSOR)
        .u64(PCM_CAPACITY - 4);
    seeds.rejected(
        "writer-off-a-record-boundary",
        record(off, 8, 3).u8(READ).done(),
    );
    let both = record(ring(Some(top)).u8(WRITE_CURSOR).u64(top), 20, 2);
    seeds.accepted("writer-wraps-past-u64-max", both.u8(READ).u8(READ).done());
}

/// A tile script for a `width` × `height` image; each dimension is written
/// raw with its top bits set, so the harness takes it as given.
fn image(width: u32, height: u32) -> Bytes {
    let raw = |value: u32| {
        if value >= 0xC000_0000 {
            value
        } else {
            value % 4096
        }
    };
    Bytes::default().u32(raw(width)).u32(raw(height))
}

pub(crate) fn tiles(seeds: &mut Seeds<'_>) {
    let mut page = image(2000, 1500);
    for op in 0..6 {
        page = page.u8(1).u8(op).raw(&[0x37; 48]);
    }
    seeds.accepted("page-2000x1500-every-question", page.done());
    // The bottom-right tile of a u32::MAX square at full resolution,
    // decoded from native samples.
    let corner = image(u32::MAX, u32::MAX)
        .u8(0)
        .u8(3)
        .u8(6)
        .u32(u32::MAX)
        .u32(u32::MAX)
        .u8(3)
        .u8(3)
        .u8(0)
        .u8(1)
        .u8(1)
        .u8(1);
    seeds.accepted("u32-max-square-corner-tile", corner.done());
    // Coordinate words: 0 is -inf, 1 is +inf, 3 is 0.0 and `u32::MAX` is
    // just inside the far edge.
    let whole = |script: Bytes| script.u32(0).u32(0).u32(1).u32(1);
    seeds.accepted("one-pixel", whole(image(1, 1).u8(0).u8(0)).done());
    let wide = image(u32::MAX, 1)
        .u8(0)
        .u8(0)
        .u32(3)
        .u32(0)
        .u32(u32::MAX)
        .u32(1);
    seeds.accepted("u32-max-by-one", wide.done());
    // Mode 1 dimensions: 2^31 + 1 wide, 2^31 tall.
    let powers = Bytes::default().u32(0x4000_011F).u32(0x4000_001F);
    seeds.accepted(
        "powers-of-two-boundaries",
        powers.u8(5).u8(2).raw(&[0x9F; 40]).done(),
    );
    let plane = whole(image(4000, 3000).u8(3).u8(0));
    let inverted = plane.u8(3).u8(0).u32(1).u32(1).u32(0).u32(0);
    seeds.accepted("infinite-rectangles", inverted.done());
    let layout = image(64, 64)
        .u8(0)
        .u8(4)
        .u32(u32::MAX)
        .u32(u32::MAX)
        .u8(0)
        .u32(2)
        .u32(0)
        .u32(0);
    seeds.accepted("layout-box-u32-max", layout.done());
    let subnormal = image(3000, 20).u8(9).u8(1).u8(1).u8(4).u8(32).u64(1);
    seeds.accepted("subnormal-view-scale", subnormal.done());
    // The bottom-right native tile of a page, past its 4 × 4 preview, under
    // the provider's chunk budget: none, which refuses the tile, and one
    // sample, which splits the tile's perimeter down to single samples.
    let budget = |width: u32, count: u16| {
        image(4000, 3000)
            .raw(&[0, 3, 0])
            .u32(4000)
            .u32(3000)
            .raw(&[3, 3, 1])
            .u32(width)
            .u32(1)
            .u16(count)
            .raw(&[1, 1, 1])
            .done()
    };
    seeds.accepted("chunk-budget-of-nothing", budget(0, 16));
    seeds.accepted("chunk-budget-of-one-sample", budget(1, 1));
}
