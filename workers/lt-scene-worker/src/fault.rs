//! A worker that confines itself and then breaks the tick rule.

use std::process::ExitCode;

use lt_format_api::stream::{
    BackendKind, BoundInfo, FrameMeta, MediaInfo, SLOTS, STREAM_PROTOCOL, StreamHost, StreamWorker,
    TrackInfo, TrackKind,
};
use lt_format_api::wire::WireError;

use crate::io;

pub fn main() -> ExitCode {
    let channel = match io::connect() {
        Ok(channel) => channel,
        Err(code) => return code,
    };
    match run(&channel) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("lt-scene-fault: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(channel: &lt_format_api::transport::Channel) -> Result<(), WireError> {
    let (hello, fds) = channel.recv::<StreamHost>(None)?;
    if !fds.is_empty() {
        return Err(WireError::Descriptors("hello takes no descriptor"));
    }
    let StreamHost::Hello { protocol, backend } = hello else {
        return Err(WireError::Protocol("expected hello"));
    };
    if protocol != STREAM_PROTOCOL || backend != BackendKind::Scene {
        return Err(WireError::Protocol("unexpected hello"));
    }
    let _ = lt_codec_worker::confine();
    channel.send(
        &StreamWorker::HelloAck {
            protocol: STREAM_PROTOCOL,
            backend: BackendKind::Scene,
            library: "lt-scene-fault".into(),
        },
        &[],
    )?;
    let (open, fds) = channel.recv::<StreamHost>(None)?;
    if !matches!(open, StreamHost::Open { .. }) || fds.len() != 1 {
        return Err(WireError::Protocol("expected open"));
    }
    channel.send(&StreamWorker::Opened(Ok(media())), &[])?;
    let (bind, fds) = channel.recv::<StreamHost>(None)?;
    if !matches!(bind, StreamHost::Bind(_)) || fds.len() != 1 {
        return Err(WireError::Protocol("expected bind"));
    }
    channel.send(
        &StreamWorker::Bound(Ok(BoundInfo {
            slots: SLOTS,
            row_stride: 64,
        })),
        &[],
    )?;
    // No tick has been sent. The host must kill this process.
    channel.send(
        &StreamWorker::FrameReady(FrameMeta {
            generation: 0,
            slot: 0,
            pts_us: 0,
            duration_us: 0,
            width: 1,
            height: 1,
        }),
        &[],
    )?;
    // Stay alive until the host's kill arrives, so the typed error is the
    // supervisor's and not a race with process exit.
    loop {
        match channel.recv::<StreamHost>(None) {
            Err(WireError::Closed) => return Ok(()),
            Err(error) => return Err(error),
            Ok(_) => {}
        }
    }
}

fn media() -> MediaInfo {
    MediaInfo {
        container: "gltf".into(),
        duration_us: None,
        width: 1,
        height: 1,
        frame_rate_milli: 0,
        seekable: false,
        tracks: vec![TrackInfo {
            kind: TrackKind::Video,
            id: 0,
            codec: "fault".into(),
            language: None,
            title: None,
            default: true,
        }],
    }
}
