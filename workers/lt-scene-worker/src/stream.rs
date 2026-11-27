//! The `lt:stream@1` socket. Frames leave only in answer to [`StreamHost::Tick`].

use std::fs::File;
use std::process::ExitCode;

use lt_format_api::scene::scene_viewport_fits;
use lt_format_api::stream::{
    BackendKind, BoundInfo, ColourInfo, ColourOutput, ColourTarget, FrameArena, FrameLayout,
    FrameMeta, MediaInfo, SLOTS, STREAM_PROTOCOL, StreamHost, StreamStats, StreamWorker, TrackInfo,
    TrackKind,
};
use lt_format_api::transport::Channel;
use lt_format_api::wire::WireError;
use lt_format_api::{Limit, ProviderError, SceneTick};

use crate::gpu::Renderer;
use crate::io::{self, read_grant, read_source};
use crate::parse::{self, MAX_BUFFERS, Scene};
use crate::raster::Camera;

struct State {
    scene: Option<Scene>,
    camera: Camera,
    arena: Option<FrameArena>,
    renderer: Renderer,
    stats: StreamStats,
    slot_busy: bool,
}

/// Serves `lt:stream@1` for one scene.
pub fn main() -> ExitCode {
    let channel = match io::connect() {
        Ok(channel) => channel,
        Err(code) => return code,
    };
    match serve(&channel) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("org.leafturn.scene: {error}");
            ExitCode::FAILURE
        }
    }
}

fn serve(channel: &Channel) -> Result<(), WireError> {
    let (hello, fds) = channel.recv::<StreamHost>(None)?;
    if !fds.is_empty() {
        return Err(WireError::Descriptors("hello takes no descriptor"));
    }
    let StreamHost::Hello { protocol, backend } = hello else {
        return Err(WireError::Protocol("expected hello"));
    };
    if protocol != STREAM_PROTOCOL {
        return Err(WireError::StreamVersion(protocol));
    }
    if backend != BackendKind::Scene {
        channel.send(&StreamWorker::Failed(ProviderError::Unsupported), &[])?;
        return Err(WireError::Protocol(
            "scene worker only serves the scene backend",
        ));
    }
    channel.send(
        &StreamWorker::HelloAck {
            protocol: STREAM_PROTOCOL,
            backend: BackendKind::Scene,
            library: "lt-scene".into(),
        },
        &[],
    )?;
    io::confine_stream(channel)?;
    let mut state = State {
        scene: None,
        camera: Camera::framed(),
        arena: None,
        renderer: Renderer::cpu(),
        stats: StreamStats::default(),
        slot_busy: false,
    };
    loop {
        let (message, mut fds) = match channel.recv::<StreamHost>(None) {
            Ok(received) => received,
            Err(WireError::Closed) => return Ok(()),
            Err(error) => return Err(error),
        };
        let expected_fds = match &message {
            StreamHost::Open { .. } => 1,
            StreamHost::Bind(caps) => 1 + usize::from(caps.audio.is_some()),
            _ => 0,
        };
        if fds.len() != expected_fds {
            return Err(WireError::Descriptors(
                "wrong descriptor count for scene message",
            ));
        }
        match message {
            StreamHost::Open {
                offset,
                len,
                name_hint: _,
            } => {
                if state.scene.is_some() {
                    return Err(WireError::Protocol("scene stream already open"));
                }
                let file = File::from(fds.pop().expect("one descriptor was checked"));
                let opened = open_scene(channel, &file, offset, len).map(|scene| {
                    state.scene = Some(scene);
                    media_info()
                });
                channel.send(&StreamWorker::Opened(opened), &[])?;
            }
            StreamHost::Bind(caps) => {
                if state.scene.is_none() || state.arena.is_some() {
                    channel.send(
                        &StreamWorker::Bound(Err(ProviderError::OutputRejected(
                            "bind needs one open and no earlier bind".into(),
                        ))),
                        &[],
                    )?;
                    continue;
                }
                if caps.audio.is_some() {
                    channel.send(&StreamWorker::Bound(Err(ProviderError::Unsupported)), &[])?;
                    continue;
                }
                if !scene_viewport_fits(caps.max_width, caps.max_height) {
                    channel.send(
                        &StreamWorker::Bound(Err(ProviderError::LimitExceeded(Limit::OutputBytes))),
                        &[],
                    )?;
                    continue;
                }
                let fd = fds.pop().expect("one descriptor was checked");
                let layout = match FrameLayout::new(caps.max_width, caps.max_height, SLOTS) {
                    Ok(layout) => layout,
                    Err(error) => {
                        channel.send(&StreamWorker::Bound(Err(error)), &[])?;
                        continue;
                    }
                };
                let arena = match FrameArena::map(&fd, layout) {
                    Ok(arena) => arena,
                    Err(error) => {
                        channel.send(
                            &StreamWorker::Bound(Err(ProviderError::OutputRejected(
                                error.to_string(),
                            ))),
                            &[],
                        )?;
                        continue;
                    }
                };
                let stride = arena.layout().row_stride();
                state.arena = Some(arena);
                channel.send(
                    &StreamWorker::Bound(Ok(BoundInfo {
                        slots: SLOTS,
                        row_stride: stride,
                    })),
                    &[],
                )?;
            }
            StreamHost::Tick(tick) => {
                if let Err(error) = draw_tick(channel, &mut state, tick) {
                    channel.send(&StreamWorker::Failed(error), &[])?;
                    return Ok(());
                }
            }
            StreamHost::Describe => {
                channel.send(
                    &StreamWorker::Described(Err(ProviderError::Unsupported)),
                    &[],
                )?;
            }
            StreamHost::Colour(target) => {
                let output = if state.scene.is_none() || state.arena.is_some() {
                    Err(ProviderError::OutputRejected(
                        "colour requires open before bind".into(),
                    ))
                } else {
                    match target {
                        ColourTarget::Srgb(_) => Ok(ColourOutput {
                            colour: ColourInfo::SRGB,
                            tone_map: None,
                        }),
                        ColourTarget::Source => Err(ProviderError::Unsupported),
                    }
                };
                channel.send(&StreamWorker::ColourSet(output), &[])?;
            }
            StreamHost::StatsRequest => channel.send(&StreamWorker::Stats(state.stats), &[])?,
            StreamHost::Play | StreamHost::Pause => {}
            StreamHost::Release { slot: 0 } if state.slot_busy => state.slot_busy = false,
            StreamHost::Release { .. } => {
                return Err(WireError::Protocol("scene did not send that slot"));
            }
            StreamHost::Grant { .. } => {
                return Err(WireError::Protocol("grant outside a buffer request"));
            }
            StreamHost::Hello { .. } => return Err(WireError::Protocol("second hello")),
            StreamHost::Confine => return Err(WireError::Protocol("second confine")),
            StreamHost::Seek { .. }
            | StreamHost::SelectTrack { .. }
            | StreamHost::SetRate { .. } => {
                channel.send(&StreamWorker::Failed(ProviderError::Unsupported), &[])?;
                return Ok(());
            }
        }
    }
}

fn open_scene(
    channel: &Channel,
    file: &File,
    offset: u64,
    len: u64,
) -> Result<Scene, ProviderError> {
    let bytes = read_source(file, offset, Some(len))?;
    let scene = parse::parse(&bytes, |uri| ask_grant(channel, uri))?;
    channel
        .send(&StreamWorker::SceneMeta(scene.bounds), &[])
        .map_err(|_| ProviderError::WorkerGone)?;
    Ok(scene)
}

fn ask_grant(channel: &Channel, uri: &str) -> Result<Vec<u8>, ProviderError> {
    channel
        .send(
            &StreamWorker::GrantRequest {
                uri: uri.to_owned(),
            },
            &[],
        )
        .map_err(|_| ProviderError::WorkerGone)?;
    let (message, mut fds) = channel
        .recv::<StreamHost>(None)
        .map_err(|_| ProviderError::WorkerGone)?;
    match message {
        StreamHost::Grant { ok: true } => {
            let fd = fds
                .pop()
                .filter(|_| fds.is_empty())
                .ok_or_else(|| ProviderError::Corrupt("grant missing descriptor".into()))?;
            read_grant(fd, MAX_BUFFERS)
        }
        StreamHost::Grant { ok: false } if fds.is_empty() => {
            Err(ProviderError::Corrupt("buffer was not granted".into()))
        }
        _ => Err(ProviderError::Corrupt("grant protocol".into())),
    }
}

fn draw_tick(channel: &Channel, state: &mut State, tick: SceneTick) -> Result<(), ProviderError> {
    if !tick.is_bounded() {
        return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
    }
    let scene = state.scene.as_ref().ok_or(ProviderError::SessionExpired)?;
    let arena = state
        .arena
        .as_ref()
        .ok_or_else(|| ProviderError::OutputRejected("tick before bind".into()))?;
    let layout = arena.layout();
    if tick.viewport_w > layout.max_width() || tick.viewport_h > layout.max_height() {
        return Err(ProviderError::OutputRejected(
            "viewport exceeds the bound box".into(),
        ));
    }
    if state.slot_busy {
        return Err(ProviderError::OutputRejected(
            "tick before slot release".into(),
        ));
    }
    state.camera.apply(tick);
    let pixels =
        state
            .renderer
            .render(scene, &state.camera, tick.viewport_w, tick.viewport_h, true)?;
    let stride = layout.row_stride() as usize;
    let row = tick.viewport_w as usize * 4;
    // SAFETY: this thread owns slot 0 until FrameReady. Release gives it back.
    let wrote = unsafe {
        arena.with_slot_mut(0, |slot| {
            for y in 0..tick.viewport_h as usize {
                let start = y * stride;
                let source = y * row;
                slot[start..start + row].copy_from_slice(&pixels[source..source + row]);
            }
        })
    };
    if wrote.is_none() {
        return Err(ProviderError::OutputRejected("slot 0 is missing".into()));
    }
    channel
        .send(
            &StreamWorker::FrameReady(FrameMeta {
                generation: 0,
                slot: 0,
                pts_us: 0,
                duration_us: i64::from(tick.dt_ms) * 1000,
                width: tick.viewport_w,
                height: tick.viewport_h,
            }),
            &[],
        )
        .map_err(|_| ProviderError::WorkerGone)?;
    state.slot_busy = true;
    state.stats.decoded += 1;
    state.stats.delivered += 1;
    Ok(())
}

fn media_info() -> MediaInfo {
    MediaInfo {
        container: "gltf".into(),
        duration_us: None,
        width: 0,
        height: 0,
        frame_rate_milli: 0,
        seekable: false,
        tracks: vec![TrackInfo {
            kind: TrackKind::Video,
            id: 0,
            codec: "gltf".into(),
            language: None,
            title: None,
            default: true,
        }],
    }
}
