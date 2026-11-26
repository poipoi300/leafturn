//! The `lt:format` socket: probe, open, describe and a bounded still preview.
//!
//! When confinement is enabled, [`lt_codec_worker::confine`] runs while the
//! process is still single-threaded and rendering uses the deterministic CPU
//! rasterizer. Unconfined runs open a headless `wgpu` device when available.

use std::collections::HashMap;
use std::fs::File;
use std::process::ExitCode;

use lt_format_api::transport::Channel;
use lt_format_api::wire::{Confinement, HostMessage, PROTOCOL_VERSION, WireError, WorkerMessage};
use lt_format_api::{AlphaMode, FrameShape, Limit, PixelFormat, ProviderError};
use memmap2::MmapMut;

use crate::document::{self, output_size};
use crate::gpu::Renderer;
use crate::io::{self, read_grant, read_source};
use crate::parse::{self, Fault, MAX_BUFFERS, Scene};
use crate::raster::Camera;

struct Session {
    scene: Scene,
}

/// Serves `lt:format` until the host closes the socket.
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
    let (hello, mut fds) = channel.recv::<HostMessage>(None)?;
    let HostMessage::Hello {
        protocol,
        arena_bytes,
        confine,
    } = hello
    else {
        return Err(WireError::Protocol("expected hello"));
    };
    if protocol != PROTOCOL_VERSION {
        return Err(WireError::Version(protocol));
    }
    let arena = fds
        .pop()
        .filter(|_| fds.is_empty())
        .ok_or(WireError::Descriptors("hello needs one arena"))?;
    let arena = File::from(arena);
    if arena.metadata()?.len() < arena_bytes {
        return Err(WireError::Descriptors("arena smaller than announced"));
    }
    let len = usize::try_from(arena_bytes).map_err(|_| WireError::TooLarge(arena_bytes))?;
    // SAFETY: the host sealed the arena against shrinking before sending it.
    let mut arena = unsafe { memmap2::MmapOptions::new().len(len).map_mut(&arena)? };
    let confinement = if confine {
        lt_codec_worker::confine()
    } else {
        Confinement::default()
    };
    let mut renderer = if confinement.seccomp {
        Renderer::cpu()
    } else {
        Renderer::open()
    };
    channel.send(
        &WorkerMessage::HelloAck {
            protocol: PROTOCOL_VERSION,
            info: document::info(),
            confinement,
        },
        &[],
    )?;
    let mut sessions: HashMap<u32, Session> = HashMap::new();
    loop {
        let (message, mut fds) = match channel.recv::<HostMessage>(None) {
            Ok(received) => received,
            Err(WireError::Closed) => return Ok(()),
            Err(error) => return Err(error),
        };
        if !fds.is_empty() && !matches!(message, HostMessage::Open { .. }) {
            return Err(WireError::Descriptors(
                "descriptor on a message that takes none",
            ));
        }
        match message {
            HostMessage::Probe { head, name_hint } => {
                channel.send(
                    &WorkerMessage::Probed(Ok(document::probe(&head, name_hint.as_deref()))),
                    &[],
                )?;
            }
            HostMessage::Open { session, len } => {
                let fd = fds
                    .pop()
                    .filter(|_| fds.is_empty())
                    .ok_or(WireError::Descriptors("open needs one source"))?;
                let file = File::from(fd);
                let opened = open_scene(channel, &file, len);
                if let Ok(scene) = &opened {
                    channel.send(&WorkerMessage::SceneMeta(scene.bounds), &[])?;
                    sessions.insert(
                        session,
                        Session {
                            scene: scene.clone(),
                        },
                    );
                }
                channel.send(&WorkerMessage::Opened(opened.map(|_| ())), &[])?;
            }
            HostMessage::Describe { session } => {
                let described = sessions
                    .get(&session)
                    .map(|_| document::description())
                    .ok_or(ProviderError::SessionExpired);
                channel.send(&WorkerMessage::Described(described), &[])?;
            }
            HostMessage::Decode { session, request } => {
                let decoded = decode_into(
                    sessions.get(&session),
                    &request,
                    &mut renderer,
                    channel,
                    &mut arena,
                );
                channel.send(&WorkerMessage::Decoded(decoded), &[])?;
            }
            HostMessage::Close { session } => {
                sessions.remove(&session);
            }
            HostMessage::List { .. } => {
                channel.send(&WorkerMessage::Listed(Err(ProviderError::Unsupported)), &[])?;
            }
            HostMessage::ReadMember { .. } => {
                channel.send(
                    &WorkerMessage::MemberRead(Err(ProviderError::Unsupported)),
                    &[],
                )?;
            }
            HostMessage::Grant { .. } => {
                return Err(WireError::Protocol("grant outside a buffer request"));
            }
            HostMessage::Hello { .. } | HostMessage::SinkReply(_) => {
                return Err(WireError::Protocol("unexpected host message"));
            }
        }
    }
}

fn open_scene(channel: &Channel, file: &File, len: Option<u64>) -> Result<Scene, ProviderError> {
    let bytes = read_source(file, len)?;
    parse::parse(&bytes, |uri| ask_grant(channel, uri), Fault::Abort)
}

fn ask_grant(channel: &Channel, uri: &str) -> Result<Vec<u8>, ProviderError> {
    channel
        .send(
            &WorkerMessage::GrantRequest {
                uri: uri.to_owned(),
            },
            &[],
        )
        .map_err(|_| ProviderError::WorkerGone)?;
    let (message, mut fds) = channel
        .recv::<HostMessage>(None)
        .map_err(|_| ProviderError::WorkerGone)?;
    match message {
        HostMessage::Grant { ok: true } => {
            let fd = fds
                .pop()
                .filter(|_| fds.is_empty())
                .ok_or_else(|| ProviderError::Corrupt("grant missing descriptor".into()))?;
            read_grant(fd, MAX_BUFFERS)
        }
        HostMessage::Grant { ok: false } => {
            Err(ProviderError::Corrupt("buffer was not granted".into()))
        }
        _ => Err(ProviderError::Corrupt("grant protocol".into())),
    }
}

fn decode_into(
    session: Option<&Session>,
    request: &lt_format_api::DecodeRequest,
    renderer: &mut Renderer,
    channel: &Channel,
    arena: &mut MmapMut,
) -> Result<(), ProviderError> {
    let session = session.ok_or(ProviderError::SessionExpired)?;
    if request.index != 0 {
        return Err(ProviderError::Unsupported);
    }
    let (width, height) = output_size(request.target)?;
    let pixels = renderer.render(&session.scene, &Camera::framed(), width, height, false);
    let shape = FrameShape {
        width,
        height,
        format: PixelFormat::Rgba8,
        alpha: AlphaMode::Opaque,
    };
    exchange_sink(channel, arena, shape, &pixels)
}

fn exchange_sink(
    channel: &Channel,
    arena: &mut [u8],
    shape: FrameShape,
    pixels: &[u8],
) -> Result<(), ProviderError> {
    expect_sink(channel, &WorkerMessage::Reserve(shape))?;
    if pixels.len() > arena.len() {
        return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
    }
    arena[..pixels.len()].copy_from_slice(pixels);
    expect_sink(
        channel,
        &WorkerMessage::WriteRows {
            first_row: 0,
            bytes: u64::try_from(pixels.len()).unwrap_or(u64::MAX),
        },
    )?;
    expect_sink(channel, &WorkerMessage::Commit)
}

fn expect_sink(channel: &Channel, message: &WorkerMessage) -> Result<(), ProviderError> {
    let reply = channel
        .send(message, &[])
        .and_then(|()| channel.recv::<HostMessage>(None));
    match reply {
        Ok((HostMessage::SinkReply(result), _)) => result,
        _ => Err(ProviderError::WorkerGone),
    }
}
