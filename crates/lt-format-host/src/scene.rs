//! Host side of a glTF scene.
//!
//! The format worker (`lt-scene-worker`) answers probe and still preview through
//! [`crate::worker::WorkerProvider`], including external-buffer grants.
//! [`ScenePages`] puts that worker in a still registry so `.glb` and `.gltf`
//! files are pages that show their preview. This module also supervises the
//! stream worker (`lt-scene-stream`). Each tick waits for one frame. The
//! supervisor kills the worker when it observes an unsolicited frame during
//! handshake or an idle check.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::net::Shutdown;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lt_command::CommandId;
use lt_format_api::scene::{
    MAX_SCENE_BUFFER_BYTES, MAX_SCENE_EDGE, MAX_SCENE_GRANTS, MAX_SCENE_SOURCE_BYTES,
    is_normalized_buffer_path,
};
use lt_format_api::stream::{
    BackendKind, BoundInfo, ClockMaster, FrameArena, FrameLayout, FrameMeta, MediaInfo, SLOTS,
    STREAM_PROTOCOL, StreamCaps, StreamHost, StreamWorker,
};
use lt_format_api::transport::Channel;
use lt_format_api::wire::WireError;
use lt_format_api::{
    ByteSource, ExternalBuffer, FormatProvider, Limit, MediaClass, ProbeResult, ProviderError,
    ProviderInfo, SceneBounds, SceneTick, Session, classify_buffer_uri,
};
use rustix::event::{PollFd, PollFlags};
use rustix::fs::{FileType, MemfdFlags, OFlags, SealFlags};
use rustix::time::Timespec;

use crate::worker::{
    ChildProcess, StartError, WorkerProvider, WorkerSpec, confinement_holds, kernel_confined, spool,
};

const CALL_TIMEOUT: Duration = Duration::from_secs(15);
const SEND_TIMEOUT: Duration = Duration::from_millis(500);

/// A scene stream that emits frames only in answer to [`SceneStream::tick`].
pub struct SceneStream {
    child: Option<ChildProcess>,
    channel: Channel,
    arena: Option<FrameArena>,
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
    /// The worker report and kernel status did not establish confinement.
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
        if bytes.len() > MAX_SCENE_SOURCE_BYTES {
            return Err(SceneError::Provider(ProviderError::LimitExceeded(
                Limit::ReadBytes,
            )));
        }
        validate_grants(&grants).map_err(SceneError::Provider)?;
        let source = sealed("lt-scene-source", bytes)
            .map_err(|error| SceneError::Start(error.to_string()))?;
        let (ours, theirs) =
            UnixStream::pair().map_err(|error| SceneError::Start(error.to_string()))?;
        ours.set_write_timeout(Some(SEND_TIMEOUT))
            .map_err(|error| SceneError::Start(error.to_string()))?;
        let child = ChildProcess::spawn(program, &[], &theirs, Some(2 << 30), &[])
            .map_err(|error| SceneError::Start(error.to_string()))?;
        drop(theirs);
        let channel = Channel::new(ours);
        let mut stream = Self {
            child: Some(child),
            channel,
            arena: None,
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
            if matches!(error, SceneError::Provider(_)) {
                stream.retire();
            } else {
                stream.kill();
            }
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
        if self.current
            && let Some(tick) = scene_tick(command, viewport_w, viewport_h)
        {
            return self.tick(tick).map(Some);
        }
        self.check_unsolicited(Duration::ZERO)?;
        Ok(None)
    }

    /// Sends one tick and returns the BGRA frame it produced.
    ///
    /// A frame found on the socket during either idle check kills the worker.
    /// Checks run before sending the tick and after copying its response.
    ///
    /// # Errors
    ///
    /// [`SceneError::TicklessFrame`], [`SceneError::Inactive`], a worker
    /// [`ProviderError`], or a dead socket.
    pub fn tick(&mut self, tick: SceneTick) -> Result<Vec<u8>, SceneError> {
        if self.dead {
            return Err(SceneError::Provider(ProviderError::WorkerGone));
        }
        self.check_unsolicited(Duration::ZERO)?;
        if !self.current {
            return Err(SceneError::Inactive);
        }
        if !tick.is_bounded() {
            return Err(SceneError::Provider(ProviderError::LimitExceeded(
                Limit::OutputBytes,
            )));
        }
        self.channel
            .send(&StreamHost::Tick(tick), &[])
            .map_err(|error| self.fail(SceneError::Wire(error)))?;
        let (meta, frame) = self.collect_frame(tick)?;
        self.check_unsolicited(Duration::ZERO)?;
        self.channel
            .send(&StreamHost::Release { slot: meta.slot }, &[])
            .map_err(|error| self.fail(SceneError::Wire(error)))?;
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
        self.check_unsolicited(timeout)
    }

    /// Waits for any pending data, then checks it without blocking on a partial message.
    fn check_unsolicited(&mut self, timeout: Duration) -> Result<(), SceneError> {
        let deadline = Instant::now().checked_add(timeout);
        loop {
            let wait = deadline.map_or(timeout, |at| at.saturating_duration_since(Instant::now()));
            let wait = Timespec::try_from(wait)
                .map_err(|error| self.fail(SceneError::Start(error.to_string())))?;
            let mut ready = [PollFd::new(&self.channel, PollFlags::IN)];
            match rustix::event::poll(&mut ready, Some(&wait)) {
                Ok(0) => return Ok(()),
                Ok(_) => break,
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(self.fail(SceneError::Wire(WireError::Io(error.into())))),
            }
        }
        let stream = self.channel.stream();
        stream
            .set_nonblocking(true)
            .map_err(|error| self.fail(SceneError::Wire(WireError::Io(error))))?;
        let message = self.channel.recv::<StreamWorker>(None);
        let error = match message {
            Ok((StreamWorker::FrameReady(_), _)) => SceneError::TicklessFrame,
            Ok(_) | Err(WireError::Timeout) => {
                SceneError::Wire(WireError::Protocol("unsolicited scene data without a tick"))
            }
            Err(error) => SceneError::Wire(error),
        };
        Err(self.fail(error))
    }

    fn handshake(
        &mut self,
        bytes: &[u8],
        name_hint: &str,
        source: &OwnedFd,
        grants: &BTreeMap<String, OwnedFd>,
    ) -> Result<(), SceneError> {
        let deadline = Instant::now() + CALL_TIMEOUT;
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
            StreamWorker::HelloAck { protocol, .. } if protocol != STREAM_PROTOCOL => {
                return Err(SceneError::Wire(WireError::StreamVersion(protocol)));
            }
            StreamWorker::HelloAck { .. } => {
                return Err(SceneError::Wire(WireError::Protocol(
                    "expected scene backend",
                )));
            }
            _ => return Err(SceneError::Wire(WireError::Protocol("expected hello ack"))),
        }
        self.channel
            .send(&StreamHost::Confine, &[])
            .map_err(SceneError::Wire)?;
        let StreamWorker::Confined(report) = self.recv_until(deadline, grants, false)? else {
            return Err(SceneError::Wire(WireError::Protocol("expected confined")));
        };
        let kernel = self
            .child
            .as_ref()
            .is_some_and(|child| kernel_confined(&child.child));
        if !confinement_holds(&report, kernel) {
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
        let layout = FrameLayout::new(MAX_SCENE_EDGE, MAX_SCENE_EDGE, SLOTS)
            .map_err(SceneError::Provider)?;
        let (arena_fd, arena) =
            FrameArena::create(layout).map_err(|error| SceneError::Start(error.to_string()))?;
        self.arena = Some(arena);
        self.channel
            .send(
                &StreamHost::Bind(StreamCaps {
                    max_width: MAX_SCENE_EDGE,
                    max_height: MAX_SCENE_EDGE,
                    max_fps: 0,
                    audio: None,
                    audio_lead_ms: 0,
                    clock: ClockMaster::Host,
                }),
                &[arena_fd.as_fd()],
            )
            .map_err(SceneError::Wire)?;
        match self.recv_until(deadline, grants, false)? {
            StreamWorker::Bound(Ok(bound))
                if bound
                    == (BoundInfo {
                        slots: SLOTS,
                        row_stride: layout.row_stride(),
                    }) =>
            {
                Ok(())
            }
            StreamWorker::Bound(Ok(_)) => Err(SceneError::Wire(WireError::Protocol(
                "invalid scene bind layout",
            ))),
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
                    if grant_requests > MAX_SCENE_GRANTS {
                        return Err(SceneError::Wire(WireError::Protocol(
                            "too many grant requests during open",
                        )));
                    }
                    let granted = is_normalized_buffer_path(&uri)
                        .then(|| grants.get(&uri))
                        .flatten();
                    if let Some(fd) = granted {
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
                StreamWorker::SceneMeta(bounds) if allow_open_meta && self.bounds.is_none() => {
                    self.bounds = Some(
                        bounds
                            .checked()
                            .map_err(|error| self.fail(SceneError::Provider(error)))?,
                    );
                }
                StreamWorker::SceneMeta(_) => {
                    return Err(SceneError::Wire(WireError::Protocol(
                        "duplicate or out-of-turn scene metadata",
                    )));
                }
                StreamWorker::FrameReady(_) => return Err(SceneError::TicklessFrame),
                other => return Ok(other),
            }
        }
    }

    fn collect_frame(&mut self, tick: SceneTick) -> Result<(FrameMeta, Vec<u8>), SceneError> {
        let deadline = Instant::now() + CALL_TIMEOUT;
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
                if (meta.width, meta.height) != (tick.viewport_w, tick.viewport_h)
                    || meta.generation != 0
                    || meta.pts_us != 0
                    || meta.duration_us != i64::from(tick.dt_ms) * 1000
                {
                    return Err(
                        self.fail(SceneError::Provider(ProviderError::OutputRejected(
                            "frame metadata differs from the tick".into(),
                        ))),
                    );
                }
                let frame = self.copy_frame(&meta).map_err(|error| self.fail(error))?;
                Ok((meta, frame))
            }
            StreamWorker::Failed(error) => {
                self.retire();
                Err(SceneError::Provider(error))
            }
            _ => Err(self.fail(SceneError::Wire(WireError::Protocol(
                "unexpected scene message during a tick",
            )))),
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
        // SAFETY: FrameReady handed over the slot. The host sends Release only
        // after this copy is complete.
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

    fn retire(&mut self) {
        self.dead = true;
        if let Some(child) = self.child.take() {
            let _ = self.channel.stream().shutdown(Shutdown::Both);
            let _ = child.retire();
        }
    }

    fn kill(&mut self) {
        self.dead = true;
        if let Some(child) = self.child.take() {
            let _ = child.stop();
        }
    }
}

impl Drop for SceneStream {
    fn drop(&mut self) {
        self.retire();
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
/// [`ProviderError::LimitExceeded`] if the grant count or source bytes exceed
/// the protocol limits, or the source exceeds the caller's `limit`.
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
    let limit = limit.min(MAX_SCENE_BUFFER_BYTES as u64);
    if source.len().is_some_and(|len| len > limit)
        || grants.len() >= MAX_SCENE_GRANTS && !grants.contains_key(&normalized)
    {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    let fd = spool(source, limit)?;
    grants.insert(normalized, fd);
    Ok(())
}

/// Checks that the host can give every grant to the worker without granting writes.
pub(crate) fn validate_grants(grants: &BTreeMap<String, OwnedFd>) -> Result<(), ProviderError> {
    if grants.len() > MAX_SCENE_GRANTS {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    for (path, fd) in grants {
        if !is_normalized_buffer_path(path) {
            return Err(ProviderError::Corrupt("grant path is not canonical".into()));
        }
        let map_io = |error: rustix::io::Errno| ProviderError::DependencyMissing(error.to_string());
        let stat = rustix::fs::fstat(fd).map_err(map_io)?;
        if stat.st_size > MAX_SCENE_BUFFER_BYTES as i64 {
            return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
        }
        let access = rustix::fs::fcntl_getfl(fd).map_err(map_io)? & OFlags::ACCMODE;
        let sealed = || {
            rustix::fs::fcntl_get_seals(fd).is_ok_and(|seals| {
                seals.contains(SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK)
            })
        };
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
            || !(access == OFlags::RDONLY || access == OFlags::RDWR && sealed())
        {
            return Err(ProviderError::DependencyMissing(
                "grant must be a read-only file or sealed memfd".into(),
            ));
        }
    }
    Ok(())
}

/// The provider ID the scene page worker reports at hello.
pub const SCENE_PROVIDER_ID: &str = "org.leafturn.scene";

/// The page worker's output arena: one RGBA preview at the largest edge.
pub const PAGE_ARENA_BYTES: u64 = (MAX_SCENE_EDGE as u64) * (MAX_SCENE_EDGE as u64) * 4;

/// How long the page worker may take to open a scene or draw its preview.
///
/// A scene within the parser's budgets opens in milliseconds, and the worker
/// refuses a draw past its pixel-test budget before starting it, so a call
/// that runs this long is stuck. Killing it sooner than the general 15 s
/// releases the shared worker, which every page's probe waits on, sooner.
pub const PAGE_CALL_DEADLINE: Duration = Duration::from_secs(5);

/// The confined page worker at `program`: its hello and every restart must
/// show confinement, its arena fits exactly one preview, and opens and draws
/// have [`PAGE_CALL_DEADLINE`]. The memory cap stays the default.
#[must_use]
pub fn page_worker_spec(program: PathBuf) -> WorkerSpec {
    let mut spec = WorkerSpec::new(program);
    spec.confine = true;
    spec.arena_bytes = PAGE_ARENA_BYTES;
    spec.deadlines.open = PAGE_CALL_DEADLINE;
    spec.deadlines.decode = PAGE_CALL_DEADLINE;
    spec
}

/// The scene page worker as a still provider, so `.glb` and `.gltf` files are
/// pages that show their preview.
///
/// A still registry probes every provider for every page, and the worker
/// answers one call at a time. Only a page named `.glb` or `.gltf`, or one
/// that starts with the binary glTF magic, is probed by the worker: any other
/// page's bytes never reach it and its probe never waits behind a scene draw.
///
/// The still path opens a scene with no buffer grants. A `.gltf` that keeps
/// its buffers or images in other files fails to open with a typed error, and
/// the worker reads nothing beside the page.
#[derive(Clone)]
pub struct ScenePages<P = WorkerProvider> {
    provider: P,
}

impl ScenePages {
    /// Starts the confined page worker at `program` with
    /// [`page_worker_spec`].
    ///
    /// # Errors
    ///
    /// The worker's [`StartError`], or [`StartError::Identity`] when the
    /// program is not the scene worker.
    pub fn start(program: PathBuf) -> Result<Self, StartError> {
        Self::new(WorkerProvider::start(page_worker_spec(program))?)
    }
}

impl<P: FormatProvider> ScenePages<P> {
    /// Wraps a provider that reports itself as the scene worker.
    ///
    /// # Errors
    ///
    /// [`StartError::Identity`] when `provider` reports another ID or any
    /// media class but [`MediaClass::Model3d`]. The host caps a worker's
    /// source at the scene limit only when it reports exactly that class.
    pub fn new(provider: P) -> Result<Self, StartError> {
        let info = provider.info();
        if info.id != SCENE_PROVIDER_ID || info.media != [MediaClass::Model3d] {
            return Err(StartError::Identity(
                format!("{} {:?}", info.id, info.media),
                format!("{SCENE_PROVIDER_ID} [Model3d]"),
            ));
        }
        Ok(Self { provider })
    }

    /// The wrapped provider.
    #[must_use]
    pub const fn provider(&self) -> &P {
        &self.provider
    }
}

/// Whether the page could be a scene: the binary glTF magic, or a `.glb` or
/// `.gltf` name.
fn may_be_scene(head: &[u8], name_hint: Option<&str>) -> bool {
    head.starts_with(b"glTF")
        || name_hint
            .and_then(|name| name.rsplit(['/', '\\']).next())
            .and_then(|name| name.rsplit_once('.'))
            .is_some_and(|(_, extension)| {
                extension.eq_ignore_ascii_case("glb") || extension.eq_ignore_ascii_case("gltf")
            })
}

impl<P: FormatProvider> FormatProvider for ScenePages<P> {
    fn info(&self) -> &ProviderInfo {
        self.provider.info()
    }

    fn supports_large_source(&self, head: &[u8]) -> bool {
        self.provider.supports_large_source(head)
    }

    fn probe(
        &mut self,
        head: &[u8],
        name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        if may_be_scene(head, name_hint) {
            self.provider.probe(head, name_hint)
        } else {
            Ok(ProbeResult::NOT_MINE)
        }
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        self.provider.open(source)
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use lt_format_api::scene::MAX_SCENE_TRIANGLES;

    fn mock_stream() -> (SceneStream, Channel) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let layout = FrameLayout::new(MAX_SCENE_EDGE, MAX_SCENE_EDGE, SLOTS).unwrap();
        let (_fd, arena) = FrameArena::create(layout).unwrap();
        (
            SceneStream {
                child: None,
                channel: Channel::new(ours),
                arena: Some(arena),
                current: true,
                bounds: None,
                info: MediaInfo {
                    container: "gltf".into(),
                    duration_us: None,
                    width: 0,
                    height: 0,
                    frame_rate_milli: 0,
                    seekable: false,
                    tracks: Vec::new(),
                },
                dead: false,
            },
            Channel::new(theirs),
        )
    }

    fn bounds() -> SceneBounds {
        SceneBounds {
            triangles: 12,
            nodes: 1,
            meshes: 1,
            ..SceneBounds::default()
        }
    }

    fn frame(width: u32, height: u32) -> StreamWorker {
        StreamWorker::FrameReady(FrameMeta {
            generation: 0,
            slot: 0,
            pts_us: 0,
            duration_us: 16_000,
            width,
            height,
        })
    }

    #[test]
    fn a_tick_requires_its_requested_viewport_and_no_new_bounds() {
        let tick = SceneTick {
            dt_ms: 16,
            viewport_w: 64,
            viewport_h: 32,
            ..SceneTick::default()
        };
        let (mut stream, worker) = mock_stream();
        worker.send(&frame(32, 64), &[]).unwrap();
        assert!(matches!(
            stream.collect_frame(tick),
            Err(SceneError::Provider(ProviderError::OutputRejected(_)))
        ));
        assert!(stream.dead);

        let (mut stream, worker) = mock_stream();
        worker
            .send(&StreamWorker::SceneMeta(bounds()), &[])
            .unwrap();
        assert!(matches!(
            stream.collect_frame(tick),
            Err(SceneError::Wire(WireError::Protocol(_)))
        ));
        assert!(stream.dead);
        assert!(stream.bounds().is_none());
    }

    #[test]
    fn an_incomplete_unsolicited_record_fails_without_waiting_for_the_payload() {
        let (mut stream, worker) = mock_stream();
        assert!(stream.expect_silent(Duration::ZERO).is_ok());
        let encoded = lt_format_api::wire::encode(&frame(32, 64)).unwrap();
        worker.stream().write_all(&encoded[..1]).unwrap();
        assert!(matches!(
            stream.expect_silent(Duration::ZERO),
            Err(SceneError::Wire(WireError::Protocol(_)))
        ));
        assert!(stream.dead);
    }

    #[test]
    fn open_validates_bounds_and_applies_the_source_cap_before_spawning() {
        let (mut stream, worker) = mock_stream();
        let invalid = SceneBounds {
            triangles: u32::try_from(MAX_SCENE_TRIANGLES).unwrap() + 1,
            ..bounds()
        };
        worker.send(&StreamWorker::SceneMeta(invalid), &[]).unwrap();
        assert!(matches!(
            stream.recv_until(Instant::now() + CALL_TIMEOUT, &BTreeMap::new(), true),
            Err(SceneError::Provider(ProviderError::OutputRejected(_)))
        ));
        assert!(stream.bounds().is_none());

        let oversized = vec![0; MAX_SCENE_SOURCE_BYTES + 1];
        assert!(matches!(
            SceneStream::open(
                Path::new("unused"),
                &oversized,
                "scene.glb",
                BTreeMap::new()
            ),
            Err(SceneError::Provider(ProviderError::LimitExceeded(
                Limit::ReadBytes
            )))
        ));
    }

    /// A provider that counts the probes and opens that reach it.
    struct Counting {
        info: ProviderInfo,
        probes: usize,
        opens: usize,
    }

    impl Counting {
        fn scene() -> Self {
            Self {
                info: ProviderInfo {
                    id: SCENE_PROVIDER_ID.into(),
                    version: "1".into(),
                    media: vec![MediaClass::Model3d],
                    extensions: vec!["glb".into(), "gltf".into()],
                },
                probes: 0,
                opens: 0,
            }
        }
    }

    impl FormatProvider for Counting {
        fn info(&self) -> &ProviderInfo {
            &self.info
        }

        fn supports_large_source(&self, head: &[u8]) -> bool {
            head == b"large"
        }

        fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
            self.probes += 1;
            Ok(ProbeResult {
                score: 90,
                media: MediaClass::Model3d,
                access: lt_format_api::AccessClass::Random,
            })
        }

        fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
            self.opens += 1;
            Err(ProviderError::Unsupported)
        }
    }

    #[test]
    fn only_pages_that_could_be_scenes_reach_the_page_worker() {
        let mut pages = ScenePages::new(Counting::scene()).unwrap();
        for (head, name) in [
            (&b"\x89PNG\r\n"[..], Some("page.png")),
            (b"{\"asset\":{}}", Some("notes.json")),
            (b"{\"asset\":{}}", None),
            (b"gltf", Some("gltf")),
            (b"", Some("dir.glb/page.png")),
            (b"", Some("dir.glb\\page.png")),
        ] {
            assert_eq!(
                pages.probe(head, name),
                Ok(ProbeResult::NOT_MINE),
                "{name:?}"
            );
        }
        assert_eq!(pages.provider().probes, 0);
        for (head, name) in [
            (&b"glTF\x02"[..], Some("page.png")),
            (b"glTF\x02", None),
            (b"{", Some("scene.GLTF")),
            (b"", Some("models/scene.Glb")),
            (b"", Some("models\\scene.gltf")),
        ] {
            assert_eq!(pages.probe(head, name).unwrap().score, 90, "{name:?}");
        }
        assert_eq!(pages.provider().probes, 5);

        assert_eq!(pages.info().id, SCENE_PROVIDER_ID);
        assert!(pages.supports_large_source(b"large"));
        assert!(!pages.supports_large_source(b"small"));
        let source = crate::source::MemorySource(std::sync::Arc::from(&b"glTF"[..]));
        assert!(matches!(
            pages.open(Box::new(source)),
            Err(ProviderError::Unsupported)
        ));
        assert_eq!(pages.provider().opens, 1);
    }

    #[test]
    fn the_page_worker_must_report_itself_as_the_scene_worker() {
        let mut other = Counting::scene();
        other.info.id = "org.example.scene".into();
        assert!(matches!(
            ScenePages::new(other),
            Err(StartError::Identity(..))
        ));
        let mut wider = Counting::scene();
        wider.info.media.push(MediaClass::Still);
        assert!(matches!(
            ScenePages::new(wider),
            Err(StartError::Identity(..))
        ));
        let mut still = Counting::scene();
        still.info.media = vec![MediaClass::Still];
        assert!(matches!(
            ScenePages::new(still),
            Err(StartError::Identity(..))
        ));
        // A program that is not a worker never says hello.
        assert!(matches!(
            ScenePages::start(PathBuf::from("/bin/true")),
            Err(StartError::Hello(..))
        ));
    }

    #[test]
    fn the_page_worker_spec_is_confined_and_sized_for_one_preview() {
        let spec = page_worker_spec(PathBuf::from("lt-scene-worker"));
        assert!(spec.confine);
        assert_eq!(spec.arena_bytes, 1 << 20);
        assert_eq!(spec.deadlines.open, PAGE_CALL_DEADLINE);
        assert_eq!(spec.deadlines.decode, PAGE_CALL_DEADLINE);
        let default = WorkerSpec::new(PathBuf::new());
        assert_eq!(spec.memory_bytes, default.memory_bytes);
        assert_eq!(spec.spool_bytes, default.spool_bytes);
        assert!(!spec.large_sources);
    }
}
