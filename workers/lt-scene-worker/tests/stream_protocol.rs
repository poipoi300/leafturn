//! Native transport conformance for the scene stream executable.
#![cfg(target_os = "linux")]

use std::io::Write;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use lt_format_api::stream::{
    BackendKind, ClockMaster, ColourInfo, ColourTarget, FrameArena, FrameLayout, SLOTS,
    STREAM_PROTOCOL, StreamCaps, StreamHost, StreamStats, StreamWorker,
};
use lt_format_api::transport::Channel;
use lt_format_api::wire::{WORKER_FD, WORKER_FD_ENV, WireError};
use lt_format_api::{ProviderError, SceneTick};

mod support;

const STREAM_WORKER: &str = env!("CARGO_BIN_EXE_lt-scene-stream");

fn spawn_worker(program: &str) -> (Child, Channel) {
    let (host, worker) = UnixStream::pair().unwrap();
    host.set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let worker_fd = worker.as_raw_fd();
    let mut command = Command::new(program);
    command
        .env(WORKER_FD_ENV, WORKER_FD.to_string())
        .stderr(Stdio::null());
    // SAFETY: the child runs only async-signal-safe descriptor operations
    // before exec. The parent keeps worker_fd open until spawn returns.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(worker_fd, WORKER_FD) == -1
                || libc::fcntl(WORKER_FD, libc::F_SETFD, 0) == -1
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().unwrap();
    (child, Channel::new(host))
}

fn deadline() -> Option<Instant> {
    Some(Instant::now() + Duration::from_secs(2))
}

fn reply(channel: &Channel) -> StreamWorker {
    let (message, fds) = channel.recv(deadline()).unwrap();
    assert!(fds.is_empty());
    message
}

fn hello(channel: &Channel, protocol: u16) {
    channel
        .send(
            &StreamHost::Hello {
                protocol,
                backend: BackendKind::Scene,
            },
            &[],
        )
        .unwrap();
}

fn confine(channel: &Channel) {
    hello(channel, STREAM_PROTOCOL);
    assert!(matches!(
        reply(channel),
        StreamWorker::HelloAck {
            protocol: STREAM_PROTOCOL,
            backend: BackendKind::Scene,
            ..
        }
    ));
    channel.send(&StreamHost::Confine, &[]).unwrap();
    assert!(matches!(reply(channel), StreamWorker::Confined(report) if report.seccomp));
}

fn bind(channel: &Channel) -> FrameArena {
    let layout = FrameLayout::new(64, 32, SLOTS).unwrap();
    let (arena_fd, arena) = FrameArena::create(layout).unwrap();
    channel
        .send(
            &StreamHost::Bind(StreamCaps {
                max_width: 64,
                max_height: 32,
                max_fps: 0,
                audio: None,
                audio_lead_ms: 0,
                clock: ClockMaster::Host,
            }),
            &[arena_fd.as_fd()],
        )
        .unwrap();
    assert!(matches!(
        reply(channel),
        StreamWorker::Bound(Ok(bound)) if bound.slots == SLOTS
            && bound.row_stride == layout.row_stride()
    ));
    arena
}

#[test]
fn a_scene_stream_uses_a_source_span_and_standard_query_replies() {
    let (mut child, channel) = spawn_worker(STREAM_WORKER);
    confine(&channel);

    let bytes = support::cube_glb();
    let mut source = tempfile::NamedTempFile::new().unwrap();
    let prefix = b"unrelated prefix";
    source.write_all(prefix).unwrap();
    source.write_all(&bytes).unwrap();
    source.write_all(b"unrelated suffix").unwrap();
    let file = std::fs::File::open(source.path()).unwrap();
    channel
        .send(
            &StreamHost::Open {
                offset: prefix.len() as u64,
                len: bytes.len() as u64,
                name_hint: Some("cube.glb".into()),
            },
            &[file.as_fd()],
        )
        .unwrap();
    assert!(matches!(reply(&channel), StreamWorker::SceneMeta(bounds) if bounds.triangles == 12));
    assert!(matches!(reply(&channel), StreamWorker::Opened(Ok(_))));

    channel.send(&StreamHost::Describe, &[]).unwrap();
    assert_eq!(
        reply(&channel),
        StreamWorker::Described(Err(ProviderError::Unsupported))
    );
    channel
        .send(&StreamHost::Colour(ColourTarget::default()), &[])
        .unwrap();
    assert!(
        matches!(reply(&channel), StreamWorker::ColourSet(Ok(output)) if output.colour == ColourInfo::SRGB)
    );

    let _arena = bind(&channel);

    let tick = SceneTick {
        dt_ms: 16,
        viewport_w: 64,
        viewport_h: 32,
        ..SceneTick::default()
    };
    channel.send(&StreamHost::Play, &[]).unwrap();
    channel.send(&StreamHost::Pause, &[]).unwrap();
    for _ in 0..2 {
        channel.send(&StreamHost::Tick(tick), &[]).unwrap();
        let StreamWorker::FrameReady(meta) = reply(&channel) else {
            panic!("only the tick may produce a frame");
        };
        assert_eq!((meta.width, meta.height), (64, 32));
        channel
            .send(&StreamHost::Release { slot: meta.slot }, &[])
            .unwrap();
    }
    channel.send(&StreamHost::StatsRequest, &[]).unwrap();
    assert_eq!(
        reply(&channel),
        StreamWorker::Stats(StreamStats {
            decoded: 2,
            delivered: 2,
            ..StreamStats::default()
        })
    );
    drop(channel);
    assert!(child.wait().unwrap().success());
}

#[test]
fn the_stream_rejects_the_previous_hello_revision() {
    let (mut child, channel) = spawn_worker(STREAM_WORKER);
    assert_eq!(STREAM_PROTOCOL, 5);
    hello(&channel, 4);
    assert!(matches!(
        channel.recv::<StreamWorker>(deadline()),
        Err(WireError::Closed)
    ));
    assert!(!child.wait().unwrap().success());
}

#[cfg(feature = "fixtures")]
#[test]
fn the_fault_peer_queues_a_frame_on_bind_and_exits_when_disconnected() {
    let (mut child, channel) = spawn_worker(env!("CARGO_BIN_EXE_lt-scene-fault"));
    confine(&channel);
    let source = tempfile::NamedTempFile::new().unwrap();
    let file = std::fs::File::open(source.path()).unwrap();
    channel
        .send(
            &StreamHost::Open {
                offset: 0,
                len: 0,
                name_hint: Some("fixture.glb".into()),
            },
            &[file.as_fd()],
        )
        .unwrap();
    assert!(matches!(reply(&channel), StreamWorker::Opened(Ok(_))));
    let _arena = bind(&channel);
    assert!(matches!(
        reply(&channel),
        StreamWorker::FrameReady(meta)
            if meta.slot == 0 && meta.generation == 0 && (meta.width, meta.height) == (1, 1)
    ));
    drop(channel);
    assert!(child.wait().unwrap().success());
}
