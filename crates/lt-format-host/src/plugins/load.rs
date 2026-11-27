//! Starting approved payloads, and holding a started plugin to its grant.
//!
//! A plugin starts only from the approved-payload store, re-hashed on the
//! way: a Wasm component with its granted memory as the instance cap, or a
//! native worker, run from a sealed copy of the checked bytes, with its
//! granted address-space cap and refused unless it confines itself. The
//! started provider must report the manifest's ID and only granted media
//! classes, and a probe that claims another media class is refused. It
//! lists the manifest's extensions, not its own.

#[cfg(any(feature = "wasm", target_os = "linux"))]
use std::sync::Arc;

use lt_format_api::{
    ByteSource, FormatProvider, MediaClass, ProbeResult, ProviderError, ProviderInfo, Session,
};

use super::PayloadHash;
use super::capability::{Grant, media_name};
use super::manager::{Activation, PluginManager};
use super::manifest::PluginKind;
use super::store::{Store, StoreError};
use crate::CallDeadlines;
use crate::registry::{Executor, Registration, Registry};
#[cfg(feature = "wasm")]
use crate::wasm::{GuestLimits, WasmConfig, WasmRuntime};

/// Why a plugin was not started.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum PluginError {
    /// No discovered plugin has this ID.
    #[error("no plugin is called {0}")]
    Unknown(String),
    /// Built-in providers are registered by the application, not loaded.
    #[error("{0} is a built-in provider")]
    Builtin(String),
    /// Nothing approved runs for it.
    #[error("{0} is not enabled")]
    NotEnabled(String),
    /// Its problems keep it from running.
    #[error("{0} cannot run until its problems are fixed")]
    Blocked(String),
    /// This build or loader has no executor for the kind.
    #[error("this build cannot run {} plugins", .0.name())]
    NoExecutor(PluginKind),
    /// The approved copy is missing or changed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The component did not compile, link or instantiate.
    #[error("the component did not load: {0}")]
    Wasm(String),
    /// The worker did not start or confine itself.
    #[error("the worker did not start: {0}")]
    Worker(String),
    /// The payload reports another provider ID.
    #[error("the payload reports provider {found}, but its manifest names {expected}")]
    Identity {
        /// The manifest's ID.
        expected: String,
        /// What the payload reports.
        found: String,
    },
    /// The payload claims a media class outside its grant.
    #[error("the payload claims {}, which is not granted", media_name(*.0))]
    UngrantedMedia(MediaClass),
    /// The registry refused it.
    #[error("{0}")]
    Registry(String),
}

/// A started plugin held to its grant.
pub struct Granted {
    inner: Box<dyn FormatProvider>,
    grant: Grant,
    /// The payload's identity with the manifest's extensions, which decide
    /// which files in folders and archives become its pages.
    info: ProviderInfo,
}

impl std::fmt::Debug for Granted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Granted")
            .field("info", &self.info)
            .field("grant", &self.grant)
            .finish()
    }
}

impl Granted {
    /// Wraps `inner` after checking that it reports `id` and only media
    /// classes `grant` allows. It lists `extensions`, the manifest's, not
    /// the payload's own.
    ///
    /// # Errors
    ///
    /// [`PluginError::Identity`] or [`PluginError::UngrantedMedia`].
    pub fn new(
        inner: Box<dyn FormatProvider>,
        id: &str,
        grant: Grant,
        extensions: Vec<String>,
    ) -> Result<Self, PluginError> {
        let info = inner.info();
        if info.id != id {
            return Err(PluginError::Identity {
                expected: id.to_owned(),
                found: info.id.clone(),
            });
        }
        if let Some(media) = info.media.iter().find(|media| !grant.allows_media(**media)) {
            return Err(PluginError::UngrantedMedia(*media));
        }
        let info = ProviderInfo {
            extensions,
            ..info.clone()
        };
        Ok(Self { inner, grant, info })
    }

    /// The grant it runs within.
    #[must_use]
    pub const fn grant(&self) -> &Grant {
        &self.grant
    }
}

impl FormatProvider for Granted {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        let verdict = self.inner.probe(head, name_hint)?;
        if verdict.score > 0 && !self.grant.allows_media(verdict.media) {
            return Err(ProviderError::OutputRejected(format!(
                "probe claimed {}, which is not granted",
                media_name(verdict.media)
            )));
        }
        Ok(verdict)
    }

    fn supports_large_source(&self, head: &[u8]) -> bool {
        self.inner.supports_large_source(head)
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        self.inner.open(source)
    }
}

/// What starts approved payloads: the Wasm runtime, if the application
/// provides one, and the call deadlines.
#[derive(Clone, Default)]
pub struct Loader {
    #[cfg(feature = "wasm")]
    wasm: Option<Arc<WasmRuntime>>,
    deadlines: CallDeadlines,
}

impl std::fmt::Debug for Loader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Loader")
            .field("deadlines", &self.deadlines)
            .finish_non_exhaustive()
    }
}

impl Loader {
    /// A loader with the default deadlines and no Wasm runtime.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts Wasm plugins on `runtime`.
    #[cfg(feature = "wasm")]
    #[must_use]
    pub fn with_wasm(mut self, runtime: Arc<WasmRuntime>) -> Self {
        self.wasm = Some(runtime);
        self
    }

    /// Uses `deadlines` for every call.
    #[must_use]
    pub const fn with_deadlines(mut self, deadlines: CallDeadlines) -> Self {
        self.deadlines = deadlines;
        self
    }

    /// The plugin kinds this build can run: Wasm with the `wasm` feature,
    /// native workers where they are confined (Linux).
    #[must_use]
    pub fn runnable_kinds() -> Vec<PluginKind> {
        let mut kinds = Vec::new();
        if cfg!(feature = "wasm") {
            kinds.push(PluginKind::Wasm);
        }
        if cfg!(target_os = "linux") {
            kinds.push(PluginKind::Native);
        }
        kinds
    }

    /// Starts the stored payload `hash` of `kind` within `grant`.
    ///
    /// # Errors
    ///
    /// The [`PluginError`] naming what failed.
    pub fn start(
        &self,
        kind: PluginKind,
        store: &Store,
        hash: PayloadHash,
        grant: &Grant,
    ) -> Result<Box<dyn FormatProvider>, PluginError> {
        match kind {
            PluginKind::Wasm => self.start_wasm(store, hash, grant),
            PluginKind::Native => self.start_native(store, hash, grant),
        }
    }

    #[cfg(feature = "wasm")]
    fn start_wasm(
        &self,
        store: &Store,
        hash: PayloadHash,
        grant: &Grant,
    ) -> Result<Box<dyn FormatProvider>, PluginError> {
        let runtime = self
            .wasm
            .as_ref()
            .ok_or(PluginError::NoExecutor(PluginKind::Wasm))?;
        let bytes = store.read(hash)?;
        let memory_bytes = usize::try_from(grant.memory_bytes())
            .map_err(|_| PluginError::Wasm("the memory grant exceeds this platform".into()))?;
        let config = WasmConfig {
            limits: GuestLimits {
                memory_bytes,
                ..GuestLimits::default()
            },
            deadlines: self.deadlines,
        };
        let provider = runtime
            .load(&bytes, config)
            .map_err(|error| PluginError::Wasm(error.to_string()))?;
        Ok(Box::new(provider))
    }

    #[cfg(not(feature = "wasm"))]
    fn start_wasm(
        &self,
        _: &Store,
        _: PayloadHash,
        _: &Grant,
    ) -> Result<Box<dyn FormatProvider>, PluginError> {
        Err(PluginError::NoExecutor(PluginKind::Wasm))
    }

    #[cfg(target_os = "linux")]
    fn start_native(
        &self,
        store: &Store,
        hash: PayloadHash,
        grant: &Grant,
    ) -> Result<Box<dyn FormatProvider>, PluginError> {
        use std::os::fd::AsRawFd as _;
        use std::path::PathBuf;

        use crate::worker::{WorkerProvider, WorkerSpec};

        // The worker starts, and restarts, from a sealed copy of the bytes
        // just checked, so no later change to the store reaches it. Each
        // child resolves this path to its own inherited descriptor before
        // exec closes it.
        let payload = Arc::new(store.sealed(hash)?);
        let program = PathBuf::from(format!("/proc/self/fd/{}", payload.as_raw_fd()));
        let spec = WorkerSpec {
            deadlines: self.deadlines,
            memory_bytes: Some(grant.memory_bytes()),
            confine: true,
            ..WorkerSpec::new(program)
        };
        let worker =
            WorkerProvider::start(spec).map_err(|error| PluginError::Worker(error.to_string()))?;
        Ok(Box::new(SealedWorker { worker, payload }))
    }

    #[cfg(not(target_os = "linux"))]
    fn start_native(
        &self,
        _: &Store,
        _: PayloadHash,
        _: &Grant,
    ) -> Result<Box<dyn FormatProvider>, PluginError> {
        Err(PluginError::NoExecutor(PluginKind::Native))
    }
}

/// A native worker and the sealed payload it starts from, which must
/// outlive it. The worker drops first.
#[cfg(target_os = "linux")]
struct SealedWorker {
    worker: crate::worker::WorkerProvider,
    payload: Arc<std::os::fd::OwnedFd>,
}

#[cfg(target_os = "linux")]
impl FormatProvider for SealedWorker {
    fn info(&self) -> &ProviderInfo {
        self.worker.info()
    }

    fn probe(
        &mut self,
        head: &[u8],
        name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        self.worker.probe(head, name_hint)
    }

    fn supports_large_source(&self, head: &[u8]) -> bool {
        self.worker.supports_large_source(head)
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let inner = self.worker.open(source)?;
        Ok(Box::new(SealedSession {
            inner,
            _payload: Arc::clone(&self.payload),
        }))
    }
}

/// A session on a [`SealedWorker`]. It can restart the worker by itself
/// after the provider is gone, by the descriptor number of the sealed copy,
/// so it keeps that copy open: once closed, the number could name any file
/// the host opens next. The session drops first.
#[cfg(target_os = "linux")]
struct SealedSession {
    inner: Box<dyn Session>,
    _payload: Arc<std::os::fd::OwnedFd>,
}

#[cfg(target_os = "linux")]
impl Session for SealedSession {
    fn describe(&mut self) -> Result<lt_format_api::Description, ProviderError> {
        self.inner.describe()
    }

    fn working_set(&self, target: lt_format_api::DecodeTarget) -> Option<u64> {
        self.inner.working_set(target)
    }

    fn sampled_region_limits(&self) -> Option<lt_format_api::SampledRegionLimits> {
        self.inner.sampled_region_limits()
    }

    fn decode_samples(
        &mut self,
        xs: &[u32],
        ys: &[u32],
        sink: &mut dyn lt_format_api::FrameSink,
    ) -> Result<(), ProviderError> {
        self.inner.decode_samples(xs, ys, sink)
    }

    fn pixel_aspect(&self) -> Option<(std::num::NonZeroU32, std::num::NonZeroU32)> {
        self.inner.pixel_aspect()
    }

    fn decode(
        &mut self,
        request: &lt_format_api::DecodeRequest,
        sink: &mut dyn lt_format_api::FrameSink,
    ) -> Result<(), ProviderError> {
        self.inner.decode(request, sink)
    }

    fn list(&mut self, cursor: u64, limit: u32) -> Result<lt_format_api::ListPage, ProviderError> {
        self.inner.list(cursor, limit)
    }

    fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
        self.inner.read_member(token, max_bytes)
    }
}

const fn executor(kind: PluginKind) -> Executor {
    match kind {
        PluginKind::Wasm => Executor::Wasm,
        PluginKind::Native => Executor::Worker,
    }
}

impl PluginManager {
    /// Starts what runs for plugin `id` within its grant: its approved
    /// payload, from the store. A plugin that is not enabled, or waits for
    /// review without an approved copy to keep serving, does not start.
    ///
    /// # Errors
    ///
    /// The [`PluginError`] naming why it did not start.
    pub fn load(&self, id: &str, loader: &Loader) -> Result<Registration, PluginError> {
        let status = self
            .status(id)
            .ok_or_else(|| PluginError::Unknown(id.to_owned()))?;
        if status.plugin.is_none() {
            return Err(PluginError::Builtin(id.to_owned()));
        }
        let active = self.active(status).ok_or_else(|| {
            if status.activation == Activation::Blocked {
                PluginError::Blocked(id.to_owned())
            } else {
                PluginError::NotEnabled(id.to_owned())
            }
        })?;
        // An enabled plugin's own payload is the approved one, so it may
        // re-stock a store that lost its copy.
        if let Some(source) = &active.source
            && !self.store().contains(active.hash)
        {
            self.store()
                .admit(source, active.hash, active.kind == PluginKind::Native)?;
        }
        let provider = loader.start(active.kind, self.store(), active.hash, &active.grant)?;
        let provider = Granted::new(provider, id, active.grant, status.extensions.clone())?;
        Ok(Registration {
            provider: Box::new(provider),
            executor: executor(active.kind),
            priority: 0,
        })
    }

    /// Starts every active plugin into `registry`, returning those that
    /// failed and why.
    pub fn register_active(
        &self,
        registry: &mut Registry,
        loader: &Loader,
    ) -> Vec<(String, PluginError)> {
        self.statuses()
            .iter()
            .filter(|status| status.plugin.is_some() && status.is_active())
            .filter_map(|status| {
                self.load(&status.id, loader)
                    .and_then(|registration| {
                        registry
                            .register(registration)
                            .map_err(|error| PluginError::Registry(error.to_string()))
                    })
                    .err()
                    .map(|error| (status.id.clone(), error))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use lt_format_api::{AccessClass, MediaClass, ProviderInfo};

    use super::*;

    struct Fake {
        info: ProviderInfo,
        claims: MediaClass,
    }

    impl FormatProvider for Fake {
        fn info(&self) -> &ProviderInfo {
            &self.info
        }

        fn probe(&mut self, head: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
            Ok(ProbeResult {
                score: head.first().copied().unwrap_or(0),
                media: self.claims,
                access: AccessClass::Random,
            })
        }

        fn supports_large_source(&self, head: &[u8]) -> bool {
            head.is_empty()
        }

        fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
            Err(ProviderError::Corrupt("fake".into()))
        }
    }

    fn fake(id: &str, media: &[MediaClass], claims: MediaClass) -> Box<dyn FormatProvider> {
        Box::new(Fake {
            info: ProviderInfo {
                id: id.into(),
                version: "1".into(),
                media: media.to_vec(),
                extensions: Vec::new(),
            },
            claims,
        })
    }

    fn stills() -> Grant {
        Grant::new([MediaClass::Still], [], 256)
    }

    #[test]
    fn a_started_plugin_must_report_its_manifest_id_and_granted_media() {
        assert_eq!(
            Granted::new(
                fake("org.example.other", &[], MediaClass::Still),
                "org.example.a",
                stills(),
                Vec::new()
            )
            .unwrap_err(),
            PluginError::Identity {
                expected: "org.example.a".into(),
                found: "org.example.other".into()
            }
        );
        let archive = fake(
            "org.example.a",
            &[MediaClass::Still, MediaClass::Archive],
            MediaClass::Still,
        );
        let error = Granted::new(archive, "org.example.a", stills(), Vec::new()).unwrap_err();
        assert_eq!(error, PluginError::UngrantedMedia(MediaClass::Archive));
        assert_eq!(
            error.to_string(),
            "the payload claims archive, which is not granted"
        );
    }

    #[test]
    fn a_probe_claiming_ungranted_media_is_refused_at_runtime() {
        let mut sneaky = Granted::new(
            fake("org.example.a", &[MediaClass::Still], MediaClass::Archive),
            "org.example.a",
            stills(),
            Vec::new(),
        )
        .unwrap();
        assert_eq!(sneaky.grant(), &stills());
        assert_eq!(
            sneaky.probe(&[9], None),
            Err(ProviderError::OutputRejected(
                "probe claimed archive, which is not granted".into()
            ))
        );
        assert_eq!(
            sneaky.probe(&[0], None).unwrap().score,
            0,
            "not mine is fine"
        );
        let mut honest = Granted::new(
            fake("org.example.a", &[MediaClass::Still], MediaClass::Still),
            "org.example.a",
            stills(),
            vec!["tst".into()],
        )
        .unwrap();
        assert_eq!(honest.probe(&[9], None).unwrap().score, 9);
        assert_eq!(honest.info().id, "org.example.a");
        // The manifest's extensions decide which files become its pages.
        assert_eq!(honest.info().extensions, ["tst"]);
        assert!(honest.supports_large_source(&[]));
        assert!(!honest.supports_large_source(&[1]));
        assert_eq!(
            honest
                .open(Box::new(crate::source::MemorySource(Vec::new().into())))
                .err(),
            Some(ProviderError::Corrupt("fake".into()))
        );
        assert!(format!("{honest:?}").contains("org.example.a"));
    }

    /// A session whose every answer is its own, and a sink it never
    /// writes to, to show what wraps the session passes each call on.
    #[cfg(target_os = "linux")]
    struct Answers;

    #[cfg(target_os = "linux")]
    struct NoSink;

    #[cfg(target_os = "linux")]
    impl lt_format_api::FrameSink for NoSink {
        fn reserve(&mut self, _: lt_format_api::FrameShape) -> Result<(), ProviderError> {
            unreachable!("the answers write nothing")
        }

        fn write_rows(&mut self, _: u32, _: &[u8]) -> Result<(), ProviderError> {
            unreachable!("the answers write nothing")
        }

        fn commit(&mut self) -> Result<(), ProviderError> {
            unreachable!("the answers write nothing")
        }
    }

    #[cfg(target_os = "linux")]
    impl Session for Answers {
        fn describe(&mut self) -> Result<lt_format_api::Description, ProviderError> {
            Err(ProviderError::Corrupt("describe".into()))
        }

        fn working_set(&self, _: lt_format_api::DecodeTarget) -> Option<u64> {
            Some(7)
        }

        fn sampled_region_limits(&self) -> Option<lt_format_api::SampledRegionLimits> {
            Some(lt_format_api::SampledRegionLimits {
                workspace: 11,
                chunks: None,
            })
        }

        fn decode_samples(
            &mut self,
            _: &[u32],
            _: &[u32],
            _: &mut dyn lt_format_api::FrameSink,
        ) -> Result<(), ProviderError> {
            Err(ProviderError::Corrupt("samples".into()))
        }

        fn pixel_aspect(&self) -> Option<(std::num::NonZeroU32, std::num::NonZeroU32)> {
            Some((std::num::NonZeroU32::MIN, std::num::NonZeroU32::MAX))
        }

        fn decode(
            &mut self,
            _: &lt_format_api::DecodeRequest,
            _: &mut dyn lt_format_api::FrameSink,
        ) -> Result<(), ProviderError> {
            Err(ProviderError::Corrupt("decode".into()))
        }

        fn list(&mut self, _: u64, _: u32) -> Result<lt_format_api::ListPage, ProviderError> {
            Err(ProviderError::Corrupt("list".into()))
        }

        fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
            Ok(vec![
                u8::try_from(token).unwrap(),
                u8::try_from(max_bytes).unwrap(),
            ])
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_sealed_session_passes_every_call_on_and_keeps_the_copy_open() {
        use std::os::fd::AsRawFd as _;

        let copy = Arc::new(std::os::fd::OwnedFd::from(
            std::fs::File::open("/dev/null").unwrap(),
        ));
        let number = copy.as_raw_fd();
        let mut session = SealedSession {
            inner: Box::new(Answers),
            _payload: Arc::clone(&copy),
        };
        drop(copy);
        assert!(
            std::fs::read_link(format!("/proc/self/fd/{number}")).is_ok(),
            "the session alone keeps the copy open"
        );
        let full = lt_format_api::DecodeTarget::Full;
        assert_eq!(
            session.describe().err(),
            Some(ProviderError::Corrupt("describe".into()))
        );
        assert_eq!(session.working_set(full), Some(7));
        assert_eq!(
            session
                .sampled_region_limits()
                .map(|limits| limits.workspace),
            Some(11)
        );
        assert_eq!(
            session.decode_samples(&[0], &[0], &mut NoSink).err(),
            Some(ProviderError::Corrupt("samples".into()))
        );
        assert_eq!(
            session.pixel_aspect(),
            Some((std::num::NonZeroU32::MIN, std::num::NonZeroU32::MAX))
        );
        let request = lt_format_api::DecodeRequest {
            index: 0,
            target: full,
        };
        assert_eq!(
            session.decode(&request, &mut NoSink).err(),
            Some(ProviderError::Corrupt("decode".into()))
        );
        assert_eq!(
            session.list(0, 1).err(),
            Some(ProviderError::Corrupt("list".into()))
        );
        assert_eq!(session.read_member(3, 4), Ok(vec![3, 4]));
    }

    #[test]
    fn the_loader_runs_what_this_build_can_run() {
        let kinds = Loader::runnable_kinds();
        assert_eq!(kinds.contains(&PluginKind::Wasm), cfg!(feature = "wasm"));
        assert_eq!(
            kinds.contains(&PluginKind::Native),
            cfg!(target_os = "linux")
        );
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let loader = Loader::new().with_deadlines(CallDeadlines::default());
        assert!(format!("{loader:?}").starts_with("Loader"));
        assert_eq!(
            loader
                .start(PluginKind::Wasm, &store, PayloadHash::of(b"x"), &stills())
                .err(),
            Some(PluginError::NoExecutor(PluginKind::Wasm)),
            "no runtime given"
        );
    }
}
