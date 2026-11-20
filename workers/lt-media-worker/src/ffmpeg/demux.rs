//! The demux thread: reads packets, routes them to the decoder queues and
//! carries out restart requests.

use std::collections::HashMap;

use ffmpeg_next::format::context::Input;
use ffmpeg_next::{Error as FfError, Packet};
use lt_format_api::ProviderError;

use super::{Flush, Item, MAX_CONSECUTIVE_BAD_PACKETS, Request, Shared, Track};

/// What the demuxer needs to know about the container.
pub(super) struct Plan {
    /// Every track, by stream index.
    pub tracks: HashMap<usize, Track>,
    /// The container's first timestamp, which media time is relative to.
    pub start_us: i64,
    /// The video stream, if any.
    pub video_index: Option<usize>,
    /// Whether an audio decoder thread runs.
    pub audio_thread: bool,
}

/// Where the next packet goes.
#[derive(Clone, Copy, Default)]
struct Route {
    audio: Option<usize>,
    subtitle: Option<usize>,
    /// Notify once if video fills before this generation can reach audio EOF.
    undated_audio: Option<u32>,
}

enum Reading {
    /// Before the first request, or after the container ended.
    Idle,
    Active,
}

pub(super) fn run(shared: &Shared, mut input: Input, plan: &Plan) {
    let mut reading = Reading::Idle;
    let mut serial = 0_u64;
    let mut route = Route::default();
    let mut generation = 0_u32;
    let mut touched = false;
    let mut bad = 0_u32;
    while !shared.stopping() {
        if let Some(request) = shared.take_request() {
            match restart(shared, &mut input, plan, &request, serial + 1, touched) {
                Ok(()) => {
                    serial += 1;
                    generation = request.generation;
                    route = Route {
                        audio: request.audio,
                        subtitle: request.subtitle,
                        undated_audio: request.audio.and_then(|index| {
                            plan.tracks
                                .get(&index)
                                .filter(|track| track.end_us.is_none())
                                .map(|_| generation)
                        }),
                    };
                    reading = Reading::Active;
                    bad = 0;
                }
                Err(error) => {
                    shared.output.fail(error);
                    break;
                }
            }
            continue;
        }
        if matches!(reading, Reading::Idle) {
            shared.wait_for_request();
            continue;
        }
        let mut packet = Packet::empty();
        match packet.read(&mut input) {
            Ok(()) => {
                touched = true;
                bad = 0;
                dispatch(shared, plan, &mut route, serial, packet);
            }
            Err(FfError::Eof) => {
                finish(shared, plan, route, serial, generation);
                reading = Reading::Idle;
            }
            Err(FfError::InvalidData) => {
                bad += 1;
                shared.output.count(0, 1);
                if bad > MAX_CONSECUTIVE_BAD_PACKETS {
                    shared.output.fail(ProviderError::Corrupt(
                        "too many unreadable packets in a row".into(),
                    ));
                    break;
                }
            }
            // The source failed: a read error latches in the IO context, so
            // there is nothing to retry.
            Err(other) => {
                shared
                    .output
                    .fail(ProviderError::Corrupt(other.to_string()));
                break;
            }
        }
    }
    shared.shut();
}

/// Applies `request`: flushes the queues, seeks, and starts epoch `serial`.
fn restart(
    shared: &Shared,
    input: &mut Input,
    plan: &Plan,
    request: &Request,
    serial: u64,
    touched: bool,
) -> Result<(), ProviderError> {
    let audio_track = request.audio.and_then(|index| plan.tracks.get(&index));
    let subtitle_track = request.subtitle.and_then(|index| plan.tracks.get(&index));
    let consumers = usize::from(plan.video_index.is_some())
        + usize::from(plan.audio_thread && audio_track.is_some());
    shared.gate.arm(serial, request.generation, consumers);
    // The demuxer and subtitle thread always participate. A disabled track
    // still has to discard the previous decoder when its thread exists.
    if request.generation != 0 {
        shared.flush_gate.arm(
            serial,
            request.generation,
            2 + usize::from(plan.video_index.is_some()) + usize::from(plan.audio_thread),
        );
    }
    let flush = |track: Option<&Track>| {
        Item::Flush(Flush {
            serial,
            generation: request.generation,
            target_us: request.target_us,
            exact: request.exact,
            track: track.cloned(),
        })
    };
    if plan.video_index.is_some() {
        shared.video.flush_with(flush(None));
    }
    if plan.audio_thread {
        shared.audio.flush_with(flush(audio_track));
    }
    shared.subtitle.flush_with(flush(subtitle_track));
    let at = request.target_us.saturating_add(plan.start_us);
    // A fresh container is already at its start.
    if touched || request.target_us > 0 {
        input
            .seek(at, ..at)
            .map_err(|error| ProviderError::Corrupt(format!("seek to {at} us: {error}")))?;
    }
    shared.flushed(serial);
    // Past the end of the audio the container holds video alone. Its end of
    // file, the only other place the audio's end is noticed, may be far off:
    // the video waits for the clock, which waits for the audio.
    if audio_track.is_some_and(|track| track.end_us.is_some_and(|end| at >= end)) {
        shared.output.audio_ended(request.generation);
    }
    Ok(())
}

/// Sends `packet` to the queue of its stream, if any decoder wants it.
fn dispatch(shared: &Shared, plan: &Plan, route: &mut Route, serial: u64, packet: Packet) {
    let index = packet.stream();
    let queue = if Some(index) == plan.video_index {
        &shared.video
    } else if Some(index) == route.audio && plan.audio_thread {
        &shared.audio
    } else if Some(index) == route.subtitle {
        &shared.subtitle
    } else {
        return;
    };
    let weight = packet.size();
    let given_up =
        || shared.pending.load(std::sync::atomic::Ordering::Acquire) || shared.stopping();
    // A request that arrives while the queue is full cancels the push; the
    // packet belongs to the epoch that is ending.
    queue.push(Item::Packet { serial, packet }, weight, given_up, || {
        if Some(index) == plan.video_index
            && let Some(generation) = route.undated_audio.take()
        {
            shared.output.audio_gap(generation);
        }
    });
}

/// The container ended: tell every consumer, or the host if none remain.
fn finish(shared: &Shared, plan: &Plan, route: Route, serial: u64, generation: u32) {
    let mut consumers = 0;
    if plan.video_index.is_some() {
        shared.video.push_marker(Item::Eof { serial });
        consumers += 1;
    }
    if plan.audio_thread {
        shared.audio.push_marker(Item::Eof { serial });
        if route.audio.is_some() {
            consumers += 1;
        }
    }
    shared.subtitle.push_marker(Item::Eof { serial });
    if consumers == 0 {
        shared.output.ended(generation);
    }
}
