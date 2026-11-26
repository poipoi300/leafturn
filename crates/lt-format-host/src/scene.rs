//! Host side of an interactive glTF scene.
//!
//! The format worker (`lt-scene-worker`) answers probe and still preview through
//! [`crate::worker::WorkerProvider`], including external-buffer grants. This
//! module supervises the stream worker (`lt-scene-stream`). It keeps a credit
//! of outstanding [`SceneTick`]s and kills the process immediately if a frame
//! arrives without one.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use lt_command::CommandId;
use lt_format_api::stream::{
    BackendKind, ClockMaster, FrameArena, FrameLayout, FrameMeta, MediaInfo, SLOTS,
    STREAM_PROTOCOL, StreamCaps, StreamHost, StreamWorker,
};
use lt_format_api::transport::Channel;
use lt_format_api::wire::WireError;
use lt_format_api::{
    ByteSource, ExternalBuffer, Limit, ProviderError, SceneBounds, SceneTick, classify_buffer_uri,
};
use rustix::event::{PollFd, PollFlags};
use rustix::fs::{MemfdFlags, SealFlags};
use rustix::time::Timespec;

use crate::worker::{ChildProcess, kernel_confined, spool};

/// How long the supervisor waits to see whether a tick produced a second frame.
const EXTRA_FRAME: Duration = Duration::from_millis(20);

/// Maximum external-buffer grant requests answered during a single `Open`.
const MAX_GRANT_REQUESTS: usize = 64;

/// A scene stream that emits frames only in answer to [`SceneStream::tick`].
pub struct SceneStream {
    child: Option<ChildProcess>,
    channel: Channel,
    arena: Option<FrameArena>,
    credit: u32,
    current: bool,
    bounds: Option<SceneBounds>,
    info: MediaInfo,
    dead: bool,
}

/// Failures of a scene stream, including the tick-less frame kill.
#[derive(Debug, thiserror::Error)]
pub enum SceneError {
    /// The process did not complete hello, open and bind.
    #[error("scene worker failed to start: {0}")]
    Start(String),
    /// `/proc` did not show no-new-privs and a seccomp filter.
    #[error("scene worker is not confined")]
    Unconfined,
    /// The socket failed.
    #[error(transparent)]
    Wire(WireError),
    /// The worker reported a typed failure.
    #[error(transparent)]
    Provider(ProviderError),
    /// A frame arrived with no outstanding tick. The process has been killed.
    #[error("scene worker sent a frame without a tick")]
    TicklessFrame,
    /// A tick was attempted while the scene page is not current.
    #[error("scene page is not current")]
    Inactive,
}

impl SceneStream {
    /// Spawns `program`, opens `bytes` and binds a 512² arena.
    ///
    /// `grants` maps a normalised relative URI to a read-only descriptor. The
    /// worker receives a duplicate only after it asks for that URI during `Open`.
    ///
    /// # Errors
    ///
    /// Start, confinement, protocol and parse failures. A frame before the
    /// first tick is [`SceneError::TicklessFrame`].
    pub fn open(
        program: &Path,
        bytes: &[u8],
        name_hint: &str,
        grants: BTreeMap<String, OwnedFd>,
    ) -> Result<Self, SceneError> {
        let source = sealed("lt-scene-source", bytes)
            .map_err(|error| SceneError::Start(error.to_string()))?;
        let (ours, theirs) =
            UnixStream::pair().map_err(|error| SceneError::Start(error.to_string()))?;
        let child = ChildProcess::spawn(program, &theirs, Some(2 << 30), &[])
            .map_err(|error| SceneError::Start(error.to_string()))?;
        drop(theirs);
        let channel = Channel::new(ours);
        let mut stream = Self {
            child: Some(child),
            channel,
            arena: None,
            credit: 0,
            current: true,
            bounds: None,
            info: MediaInfo {
                container: String::new(),
                duration_us: None,
                width: 0,
                height: 0,
                frame_rate_milli: 0,
                seekable: false,
                tracks: Vec::new(),
            },
            dead: false,
        };
        if let Err(error) = stream.handshake(bytes, name_hint, &source, &grants) {
            stream.kill();
            return Err(error);
        }
        Ok(stream)
    }

    /// Bounds the worker reported while opening, when it did.
    #[must_use]
    pub fn bounds(&self) -> Option<SceneBounds> {
        self.bounds
    }

    /// What `Open` reported.
    #[must_use]
    pub fn info(&self) -> &MediaInfo {
        &self.info
    }

    /// The worker pid, when it is still running.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(|child| child.child.id())
    }

    /// Whether this scene page is currently displayed and eligible to receive ticks.
    #[must_use]
    pub const fn is_current(&self) -> bool {
        self.current
    }

    /// Marks whether this scene page is currently shown. While `false`, no host
    /// `Tick` is sent to the worker.
    pub fn set_current(&mut self, current: bool) {
        self.current = current;
    }

    /// Dispatches a standard command ID as one `Tick`, only while the page is current.
    ///
    /// Returns `Ok(None)` without ticking when the page is not current or when
    /// `command` is not a scene-camera command. Any unsolicited frame already
    /// queued from the worker still triggers an immediate kill.
    ///
    /// # Errors
    ///
    /// [`SceneError::TicklessFrame`], a worker [`ProviderError`], or a dead socket.
    pub fn dispatch_command(
        &mut self,
        command: CommandId,
        viewport_w: u32,
        viewport_h: u32,
    ) -> Result<Option<Vec<u8>>, SceneError> {
        if self.dead {
            return Err(SceneError::Provider(ProviderError::WorkerGone));
        }
        self.check_unsolicited()?;
        if !self.current {
            return Ok(None);
        }
        let Some(tick) = scene_tick(command, viewport_w, viewport_h) else {
            return Ok(None);
        };
        self.tick(tick).map(Some)
    }

    /// Sends one tick and returns the BGRA frame it produced.
    ///
    /// Any frame already pending before the tick, a second frame for the same
    /// tick, or any frame when no tick is outstanding kills the worker.
    ///
    /// # Errors
    ///
    /// [`SceneError::TicklessFrame`], [`SceneError::Inactive`], a worker
    /// [`ProviderError`], or a dead socket.
    pub fn tick(&mut self, tick: SceneTick) -> Result<Vec<u8>, SceneError> {
        if self.dead {
            return Err(SceneError::Provider(ProviderError::WorkerGone));
        }
        self.check_unsolicited()?;
        if !self.current {
            return Err(SceneError::Inactive);
        }
        if !tick.is_bounded() {
            return Err(SceneError::Provider(ProviderError::LimitExceeded(
                Limit::OutputBytes,
            )));
        }
        self.credit = self.credit.saturating_add(1);
        self.channel
            .send(&StreamHost::Tick(tick), &[])
            .map_err(|error| self.fail(SceneError::Wire(error)))?;
        let frame = self.collect_frame()?;
        self.ensure_single_frame()?;
        Ok(frame)
    }

    /// Waits until `timeout` for silence. Any unsolicited frame kills the worker.
    ///
    /// # Errors
    ///
    /// [`SceneError::TicklessFrame`] when a frame arrives, and socket errors.
    pub fn expect_silent(&mut self, timeout: Duration) -> Result<(), SceneError> {
        if self.dead {
            return Err(SceneError::Provider(ProviderError::WorkerGone));
        }
        let deadline = Instant::now() + timeout;
        match self.channel.recv::<StreamWorker>(Some(deadline)) {
            Err(WireError::Timeout) => Ok(()),
            Ok((StreamWorker::FrameReady(_), _)) => {
                self.kill();
                Err(SceneError::TicklessFrame)
            }
            Ok((StreamWorker::GrantRequest { .. }, _)) => Err(self.fail(SceneError::Wire(
                WireError::Protocol("grant request while idle"),
            ))),
            Ok(_) => Err(self.fail(SceneError::Wire(WireError::Protocol(
                "unexpected scene message while idle",
            )))),
            Err(error) => Err(self.fail(SceneError::Wire(error))),
        }
    }

    /// Non-blocking check for any unsolicited worker message while `credit == 0`.
    fn check_unsolicited(&mut self) -> Result<(), SceneError> {
        let mut ready = [PollFd::new(&self.channel, PollFlags::IN)];
        let zero = Timespec::default();
        let count = rustix::event::poll(&mut ready, Some(&zero))
            .map_err(|error| self.fail(SceneError::Wire(WireError::Io(error.into()))))?;
        if count == 0 {
            return Ok(());
        }
        let deadline = Instant::now() + Duration::from_millis(200);
        match self.channel.recv::<StreamWorker>(Some(deadline)) {
            Ok((StreamWorker::FrameReady(_), _)) => {
                self.kill();
                Err(SceneError::TicklessFrame)
            }
            Ok(_) => Err(self.fail(SceneError::Wire(WireError::Protocol(
                "unsolicited scene message before tick",
            )))),
            Err(error) => Err(self.fail(SceneError::Wire(error))),
        }
    }

    fn handshake(
        &mut self,
        bytes: &[u8],
        name_hint: &str,
        source: &OwnedFd,
        grants: &BTreeMap<String, OwnedFd>,
    ) -> Result<(), SceneError> {
        let deadline = Instant::now() + Duration::from_secs(15);
        self.channel
            .send(
                &StreamHost::Hello {
                    protocol: STREAM_PROTOCOL,
                    backend: BackendKind::Scene,
                },
                &[],
            )
            .map_err(SceneError::Wire)?;
        match self.recv_until(deadline, grants, false)? {
            StreamWorker::HelloAck {
                protocol, backend, ..
            } if protocol == STREAM_PROTOCOL && backend == BackendKind::Scene => {}
            StreamWorker::HelloAck { protocol, .. } => {
                return Err(SceneError::Wire(WireError::Version(protocol)));
            }
            _ => return Err(SceneError::Wire(WireError::Protocol("expected hello ack"))),
        }
        let confined = self
            .child
            .as_ref()
            .is_some_and(|child| kernel_confined(&child.child));
        if !confined {
            return Err(SceneError::Unconfined);
        }
        self.channel
            .send(
                &StreamHost::Open {
                    offset: 0,
                    len: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
                    name_hint: Some(name_hint.to_owned()),
                },
                &[source.as_fd()],
            )
            .map_err(SceneError::Wire)?;
        match self.recv_until(deadline, grants, true)? {
            StreamWorker::Opened(Ok(info)) => self.info = info,
            StreamWorker::Opened(Err(error)) => return Err(SceneError::Provider(error)),
            _ => return Err(SceneError::Wire(WireError::Protocol("expected opened"))),
        }
        let layout = FrameLayout::new(512, 512, SLOTS).map_err(SceneError::Provider)?;
        let (arena_fd, arena) =
            FrameArena::create(layout).map_err(|error| SceneError::Start(error.to_string()))?;
        self.arena = Some(arena);
        self.channel
            .send(
                &StreamHost::Bind(StreamCaps {
                    max_width: 512,
                    max_height: 512,
                    max_fps: 0,
                    audio: None,
                    audio_lead_ms: 0,
                    clock: ClockMaster::Host,
                }),
                &[arena_fd.as_fd()],
            )
            .map_err(SceneError::Wire)?;
        match self.recv_until(deadline, grants, false)? {
            StreamWorker::Bound(Ok(_)) => Ok(()),
            StreamWorker::Bound(Err(error)) => Err(SceneError::Provider(error)),
            _ => Err(SceneError::Wire(WireError::Protocol("expected bound"))),
        }
    }

    fn recv_until(
        &mut self,
        deadline: Instant,
        grants: &BTreeMap<String, OwnedFd>,
        allow_open_meta: bool,
    ) -> Result<StreamWorker, SceneError> {
        let mut grant_requests = 0_usize;
        loop {
            let (message, fds) = self
                .channel
                .recv::<StreamWorker>(Some(deadline))
                .map_err(SceneError::Wire)?;
            if !fds.is_empty() {
                return Err(SceneError::Wire(WireError::Descriptors(
                    "scene worker sent a descriptor",
                )));
            }
            match message {
                StreamWorker::GrantRequest { uri } if allow_open_meta => {
                    grant_requests += 1;
                    if grant_requests > MAX_GRANT_REQUESTS {
                        return Err(SceneError::Wire(WireError::Protocol(
                            "too many grant requests during open",
                        )));
                    }
                    let valid_uri = matches!(
                        classify_buffer_uri(&uri),
                        Ok(ExternalBuffer::Relative(ref normalized)) if normalized == &uri
                    );
                    if let Some(fd) = valid_uri.then(|| grants.get(&uri)).flatten() {
                        self.channel
                            .send(&StreamHost::Grant { ok: true }, &[fd.as_fd()])
                            .map_err(SceneError::Wire)?;
                    } else {
                        self.channel
                            .send(&StreamHost::Grant { ok: false }, &[])
                            .map_err(SceneError::Wire)?;
                    }
                }
                StreamWorker::GrantRequest { .. } => {
                    return Err(SceneError::Wire(WireError::Protocol(
                        "grant request outside open",
                    )));
                }
                StreamWorker::SceneMeta(bounds) if allow_open_meta => self.bounds = Some(bounds),
                StreamWorker::SceneMeta(_) => {
                    return Err(SceneError::Wire(WireError::Protocol(
                        "scene metadata outside open",
                    )));
                }
                StreamWorker::FrameReady(_) if self.credit == 0 => {
                    self.kill();
                    return Err(SceneError::TicklessFrame);
                }
                other => return Ok(other),
            }
        }
    }

    fn collect_frame(&mut self) -> Result<Vec<u8>, SceneError> {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let (message, fds) = self
                .channel
                .recv::<StreamWorker>(Some(deadline))
                .map_err(|error| self.fail(SceneError::Wire(error)))?;
            if !fds.is_empty() {
                return Err(self.fail(SceneError::Wire(WireError::Descriptors(
                    "scene worker sent a descriptor",
                ))));
            }
            match message {
                StreamWorker::FrameReady(meta) => {
                    if self.credit == 0 {
                        self.kill();
                        return Err(SceneError::TicklessFrame);
                    }
                    self.credit -= 1;
                    return self.copy_frame(&meta);
                }
                StreamWorker::Failed(error) => {
                    self.credit = self.credit.saturating_sub(1);
                    return Err(SceneError::Provider(error));
                }
                StreamWorker::SceneMeta(bounds) => self.bounds = Some(bounds),
                _ => {
                    return Err(self.fail(SceneError::Wire(WireError::Protocol(
                        "unexpected scene message during a tick",
                    ))));
                }
            }
        }
    }

    fn ensure_single_frame(&mut self) -> Result<(), SceneError> {
        let deadline = Instant::now() + EXTRA_FRAME;
        match self.channel.recv::<StreamWorker>(Some(deadline)) {
            Err(WireError::Timeout) => Ok(()),
            Ok((StreamWorker::FrameReady(_), _)) => {
                self.kill();
                Err(SceneError::TicklessFrame)
            }
            Ok(_) => Err(self.fail(SceneError::Wire(WireError::Protocol(
                "extra scene message after a frame",
            )))),
            Err(error) => Err(self.fail(SceneError::Wire(error))),
        }
    }

    fn copy_frame(&self, meta: &FrameMeta) -> Result<Vec<u8>, SceneError> {
        let arena = self.arena.as_ref().ok_or_else(|| {
            SceneError::Provider(ProviderError::OutputRejected(
                "frame before arena bind".into(),
            ))
        })?;
        let stride = arena.layout().row_stride() as usize;
        let row = meta.width as usize * 4;
        // SAFETY: the worker has handed over the slot and will not write it
        // again until the next tick, which has not been sent.
        let bytes =
            unsafe { arena.frame(meta.slot, meta.width, meta.height) }.ok_or_else(|| {
                SceneError::Provider(ProviderError::OutputRejected(
                    "frame does not fit the arena".into(),
                ))
            })?;
        let mut out = vec![0_u8; row * meta.height as usize];
        for y in 0..meta.height as usize {
            out[y * row..(y + 1) * row].copy_from_slice(&bytes[y * stride..y * stride + row]);
        }
        Ok(out)
    }

    fn fail(&mut self, error: SceneError) -> SceneError {
        self.kill();
        error
    }

    fn kill(&mut self) {
        self.dead = true;
        self.credit = 0;
        if let Some(child) = self.child.take() {
            let _ = child.stop();
        }
    }
}

impl Drop for SceneStream {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Spools a host-owned [`ByteSource`] into a sealed read-only descriptor and
/// registers it under the normalised relative `uri`.
///
/// The worker never sees a filesystem path: it receives a duplicate of the
/// sealed descriptor only when it requests `uri` during `Open`.
///
/// # Errors
///
/// [`ProviderError::Corrupt`] if `uri` is not a safe relative path, or
/// [`ProviderError::LimitExceeded`] if `source` exceeds `limit`.
pub fn grant_source(
    grants: &mut BTreeMap<String, OwnedFd>,
    uri: &str,
    source: &dyn ByteSource,
    limit: u64,
) -> Result<(), ProviderError> {
    let ExternalBuffer::Relative(normalized) = classify_buffer_uri(uri)? else {
        return Err(ProviderError::Corrupt(
            "grant URI must be a relative path".into(),
        ));
    };
    let fd = spool(source, limit)?;
    grants.insert(normalized, fd);
    Ok(())
}

/// The tick a scene-camera command sends while the page is current.
///
/// `dt_ms` is one frame at 60 Hz. The viewport is the caller's. Reset and the
/// directional deltas come from [`CommandId::scene_camera`].
#[must_use]
pub fn scene_tick(command: CommandId, viewport_w: u32, viewport_h: u32) -> Option<SceneTick> {
    let delta = command.scene_camera()?;
    Some(SceneTick {
        dt_ms: 16,
        orbit_yaw: delta.orbit_yaw,
        orbit_pitch: delta.orbit_pitch,
        pan_x: delta.pan_x,
        pan_y: delta.pan_y,
        zoom: delta.zoom,
        viewport_w,
        viewport_h,
        reset: delta.reset,
    })
}

fn sealed(name: &str, bytes: &[u8]) -> std::io::Result<OwnedFd> {
    let fd = rustix::fs::memfd_create(name, MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?;
    let mut file = File::from(fd);
    file.write_all(bytes)?;
    rustix::fs::fcntl_add_seals(
        &file,
        SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL,
    )?;
    Ok(file.into())
}
