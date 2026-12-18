//! Starting approved payloads, and holding a started plugin to its grant.
//!
//! A plugin starts only from the approved-payload store, re-hashed on the
//! way: a Wasm component with its granted memory as the instance cap, in
//! the confined Wasm worker when the application provides one and in the
//! reader's own process otherwise, or a native worker, run from a sealed
//! copy of the checked bytes, with its granted address-space cap and
//! host-enforced pre-exec confinement. The
//! started provider must report the manifest's ID and only granted media
//! classes, and a probe that claims another media class is refused. It
//! lists the manifest's extensions, not its own.

use std::path::{Path, PathBuf};
#[cfg(feature = "wasm")]
use std::sync::Arc;

use lt_format_api::{
    ByteSource, FormatProvider, MediaClass, ProbeResult, ProviderError, ProviderInfo, Session,
};

use super::PayloadHash;
use super::capability::{Grant, media_name};
use super::manager::{Activation, PluginManager};
use super::manifest::PluginKind;
use super::store::{Store, StoreError};
use super::trust::TrustLevel;
use crate::CallDeadlines;
use crate::registry::{Executor, Registration, Registry, SharedProvider};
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
    /// The worker could not start under host confinement.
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

/// Where a started plugin's code runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isolation {
    /// In a separate, confined worker process.
    Worker,
    /// Inside the application's own process, held only by Wasmtime.
    InProcess,
}

/// One plugin started for the whole application. Every registry the
/// application builds shares this instance, so the payload is read from the
/// store, re-hashed and started once, not once per page.
#[derive(Clone, Debug)]
pub struct StartedPlugin {
    /// Display name, from its manifest.
    pub name: String,
    /// The payload that runs.
    pub hash: PayloadHash,
    /// The trust level of the payload that runs.
    pub trust: TrustLevel,
    /// Where it runs.
    pub isolation: Isolation,
    /// The started provider, which reports the manifest's ID and extensions.
    pub provider: SharedProvider,
}

impl StartedPlugin {
    /// Provider ID.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.provider.info().id
    }
}

/// The plugins an application started, in provider ID order.
#[derive(Clone, Debug, Default)]
pub struct RunningPlugins(Vec<StartedPlugin>);

impl RunningPlugins {
    /// The started plugins.
    #[must_use]
    pub fn plugins(&self) -> &[StartedPlugin] {
        &self.0
    }

    /// Whether nothing started.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// These plugins and those `later` started, in provider ID order.
    #[must_use]
    pub fn merged(mut self, later: Self) -> Self {
        self.0.extend(later.0);
        self.0.sort_by(|left, right| left.id().cmp(right.id()));
        self
    }

    /// Adds every started plugin to `registry`, after its built-in
    /// providers, returning those it refused and why. One whose ID a
    /// built-in already holds, or that panicked, is left out.
    pub fn register_into(&self, registry: &mut Registry) -> Vec<(String, PluginError)> {
        self.0
            .iter()
            .filter_map(|started| {
                registry
                    .register_shared(&started.provider)
                    .err()
                    .map(|error| {
                        (
                            started.id().to_owned(),
                            PluginError::Registry(error.to_string()),
                        )
                    })
            })
            .collect()
    }

    /// `id@sha256` for each started plugin, joined with `;`: what decodes
    /// cached under one set of plugins must not be reused under another.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        self.0
            .iter()
            .map(|started| format!("{}@{}", started.id(), started.hash))
            .collect::<Vec<_>>()
            .join(";")
    }

    /// What the persistent banner says while unsigned plugins run, naming
    /// each one that runs inside Leafturn rather than in a confined worker.
    #[must_use]
    pub fn banner(&self) -> Option<String> {
        super::present::banner(self.0.iter().map(|started| {
            (
                started.name.as_str(),
                started.id(),
                started.trust,
                started.isolation,
            )
        }))
    }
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

/// What holds the confined Wasm worker's memory, as its probe found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerBound {
    /// A transient systemd user scope whose cgroup caps the worker's
    /// memory, with swap off.
    Scope,
    /// An address-space limit (`RLIMIT_AS`) on the worker, started as the
    /// application's own child: where no user manager grants a scope, as in
    /// the Flatpak.
    AddressSpace,
}

/// Why the confined Wasm worker cannot run Wasm plugins, as its probe found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerProbeError {
    /// The system answered that it cannot: the helper is missing, or it
    /// could not confine itself either in a capped scope or under an
    /// address-space limit.
    Unavailable(String),
    /// Neither way passed, and one got no answer: its probe ran out of
    /// time, was killed, or it or the helper ran short of processes,
    /// descriptors or memory. The same system may answer when asked again.
    NoAnswer(String),
}

impl WorkerProbeError {
    /// Whether the system answered that the worker cannot run.
    #[must_use]
    pub const fn is_definite(&self) -> bool {
        matches!(self, Self::Unavailable(_))
    }
}

impl std::fmt::Display for WorkerProbeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Unavailable(reason) | Self::NoAnswer(reason)) = self;
        formatter.write_str(reason)
    }
}

impl std::error::Error for WorkerProbeError {}

/// What starts approved payloads: the confined Wasm worker or the Wasm
/// runtime, if the application provides either, and the call deadlines.
#[derive(Clone, Default)]
pub struct Loader {
    #[cfg(feature = "wasm")]
    wasm: Option<Arc<WasmRuntime>>,
    wasm_worker: Option<(PathBuf, WorkerBound)>,
    deadlines: CallDeadlines,
}

impl std::fmt::Debug for Loader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Loader")
            .field("wasm_worker", &self.wasm_worker)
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

    /// Starts every Wasm plugin in the confined worker `helper`, the
    /// `lt-wasm-worker` program, with its memory held by `bound`, instead of
    /// any Wasm runtime this loader has. A plugin whose worker does not
    /// start fails; it never falls back to running in process. Check the
    /// system with [`Self::probe_wasm_worker`] first, which finds `bound`.
    #[must_use]
    pub fn with_wasm_worker(mut self, helper: PathBuf, bound: WorkerBound) -> Self {
        self.wasm_worker = Some((helper, bound));
        self
    }

    /// Whether this system can run Wasm plugins in the confined worker
    /// `helper`, and what holds its memory: this build has one, `helper` is
    /// a file, and on Linux it confines itself either in a memory-capped
    /// scope a systemd user manager grants or, failing that, under an
    /// address-space limit as the application's own child, in the few
    /// seconds a reader's start can wait.
    ///
    /// # Errors
    ///
    /// Why it cannot, in one line, and whether the system answered.
    pub fn probe_wasm_worker(helper: &Path) -> Result<WorkerBound, WorkerProbeError> {
        Self::probe_wasm_worker_within(helper, WASM_PROBE_TIMEOUT)
    }

    /// [`Self::probe_wasm_worker`], giving the user manager and the helper
    /// `timeout` to answer each way of bounding it.
    ///
    /// # Errors
    ///
    /// Why it cannot, in one line, and whether the system answered.
    pub fn probe_wasm_worker_within(
        helper: &Path,
        timeout: std::time::Duration,
    ) -> Result<WorkerBound, WorkerProbeError> {
        probe_confined_wasm(helper, timeout)
    }

    /// Whether this build can run Wasm plugins in the confined worker: one
    /// with the `wasm` feature for 64-bit little-endian x86 or Arm Linux.
    #[must_use]
    pub const fn supports_wasm_worker() -> bool {
        cfg!(all(
            target_os = "linux",
            feature = "wasm",
            target_pointer_width = "64",
            target_endian = "little",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))
    }

    /// Where a plugin of `kind` that this loader starts runs.
    #[must_use]
    pub const fn isolation(&self, kind: PluginKind) -> Isolation {
        match kind {
            PluginKind::Wasm if self.wasm_worker.is_none() => Isolation::InProcess,
            PluginKind::Wasm | PluginKind::Native => Isolation::Worker,
        }
    }

    /// Uses `deadlines` for every call.
    #[must_use]
    pub const fn with_deadlines(mut self, deadlines: CallDeadlines) -> Self {
        self.deadlines = deadlines;
        self
    }

    /// The plugin kinds this build can run: Wasm with the `wasm` feature,
    /// installed native workers on 64-bit little-endian x86 and Arm Linux.
    #[must_use]
    pub fn runnable_kinds() -> Vec<PluginKind> {
        let mut kinds = Vec::new();
        if cfg!(feature = "wasm") {
            kinds.push(PluginKind::Wasm);
        }
        if Self::supports_native_plugins() {
            kinds.push(PluginKind::Native);
        }
        kinds
    }

    /// Whether the loader can run a separately installed native plugin with
    /// host-applied confinement. Bundled worker support is independent of this.
    #[must_use]
    pub const fn supports_native_plugins() -> bool {
        cfg!(all(
            target_os = "linux",
            target_pointer_width = "64",
            target_endian = "little",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))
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

    fn start_wasm(
        &self,
        store: &Store,
        hash: PayloadHash,
        grant: &Grant,
    ) -> Result<Box<dyn FormatProvider>, PluginError> {
        match &self.wasm_worker {
            Some((helper, bound)) => {
                start_confined_wasm(helper, *bound, store.read(hash)?, grant, self.deadlines)
            }
            None => self.start_in_process_wasm(store, hash, grant),
        }
    }

    #[cfg(feature = "wasm")]
    fn start_in_process_wasm(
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
    fn start_in_process_wasm(
        &self,
        _: &Store,
        _: PayloadHash,
        _: &Grant,
    ) -> Result<Box<dyn FormatProvider>, PluginError> {
        Err(PluginError::NoExecutor(PluginKind::Wasm))
    }

    #[cfg(all(
        target_os = "linux",
        target_pointer_width = "64",
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    fn start_native(
        &self,
        store: &Store,
        hash: PayloadHash,
        grant: &Grant,
    ) -> Result<Box<dyn FormatProvider>, PluginError> {
        let payload = store.sealed(hash)?;
        let worker = crate::worker::WorkerProvider::start_sealed(
            payload,
            grant.memory_bytes(),
            self.deadlines,
        )
        .map_err(|error| PluginError::Worker(error.to_string()))?;
        Ok(Box::new(worker))
    }

    #[cfg(not(all(
        target_os = "linux",
        target_pointer_width = "64",
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )))]
    fn start_native(
        &self,
        _: &Store,
        _: PayloadHash,
        _: &Grant,
    ) -> Result<Box<dyn FormatProvider>, PluginError> {
        Err(PluginError::NoExecutor(PluginKind::Native))
    }
}

#[cfg(all(
    target_os = "linux",
    feature = "wasm",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn probe_confined_wasm(
    helper: &Path,
    timeout: std::time::Duration,
) -> Result<WorkerBound, WorkerProbeError> {
    if !helper.is_file() {
        return Err(WorkerProbeError::Unavailable(format!(
            "{} is not installed",
            helper.display()
        )));
    }
    crate::wasm::worker::probe(helper, timeout)
}

#[cfg(not(all(
    target_os = "linux",
    feature = "wasm",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn probe_confined_wasm(_: &Path, _: std::time::Duration) -> Result<WorkerBound, WorkerProbeError> {
    Err(WorkerProbeError::Unavailable(
        "this build has no confined Wasm worker".into(),
    ))
}

/// How long [`Loader::probe_wasm_worker`] gives the user manager and the
/// helper.
const WASM_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Starts the component `bytes` in the confined worker `helper` within
/// `grant`: its memory is each instance's cap, and `bound` holds the
/// worker to what that grant and component need.
#[cfg(all(
    target_os = "linux",
    feature = "wasm",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn start_confined_wasm(
    helper: &Path,
    bound: WorkerBound,
    bytes: Vec<u8>,
    grant: &Grant,
    deadlines: CallDeadlines,
) -> Result<Box<dyn FormatProvider>, PluginError> {
    use crate::wasm::worker::{MemoryLimits, start};
    let guest = usize::try_from(grant.memory_bytes())
        .ok()
        .and_then(std::num::NonZeroUsize::new)
        .ok_or_else(|| PluginError::Wasm("the memory grant exceeds this platform".into()))?;
    let memory =
        MemoryLimits::for_plugin(bound, guest, u64::try_from(bytes.len()).unwrap_or(u64::MAX));
    let worker = start(
        helper,
        bound,
        crate::source::MemorySource(bytes.into()),
        memory,
        deadlines,
    )
    .map_err(|error| PluginError::Worker(error.to_string()))?;
    Ok(Box::new(worker))
}

#[cfg(not(all(
    target_os = "linux",
    feature = "wasm",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
fn start_confined_wasm(
    _: &Path,
    _: WorkerBound,
    _: Vec<u8>,
    _: &Grant,
    _: CallDeadlines,
) -> Result<Box<dyn FormatProvider>, PluginError> {
    Err(PluginError::NoExecutor(PluginKind::Wasm))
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

    /// Starts once, for every registry the application builds, each active
    /// plugin whose kind and running grant `serves` accepts, returning those
    /// that failed and why. A plugin `serves` refuses is not started at all.
    #[must_use]
    pub fn start_active(
        &self,
        loader: &Loader,
        serves: impl Fn(PluginKind, &Grant) -> bool,
    ) -> (RunningPlugins, Vec<(String, PluginError)>) {
        let mut running = Vec::new();
        let mut failures = Vec::new();
        for status in self.statuses() {
            if status.plugin.is_none() {
                continue;
            }
            let Some(active) = self.active(status) else {
                continue;
            };
            if !serves(active.kind, &active.grant) {
                continue;
            }
            match self.load(&status.id, loader) {
                Ok(registration) => running.push(StartedPlugin {
                    name: status.name.clone(),
                    hash: active.hash,
                    trust: active.trust,
                    isolation: loader.isolation(active.kind),
                    provider: SharedProvider::new(registration),
                }),
                Err(error) => failures.push((status.id.clone(), error)),
            }
        }
        (RunningPlugins(running), failures)
    }

    /// Starts every active plugin into `registry`, returning those that
    /// failed and why.
    pub fn register_active(
        &self,
        registry: &mut Registry,
        loader: &Loader,
    ) -> Vec<(String, PluginError)> {
        let (running, mut failures) = self.start_active(loader, |_, _| true);
        failures.extend(running.register_into(registry));
        failures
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

    #[test]
    fn the_loader_runs_what_this_build_can_run() {
        let kinds = Loader::runnable_kinds();
        assert_eq!(kinds.contains(&PluginKind::Wasm), cfg!(feature = "wasm"));
        assert_eq!(
            kinds.contains(&PluginKind::Native),
            cfg!(all(
                target_os = "linux",
                target_pointer_width = "64",
                target_endian = "little",
                any(target_arch = "x86_64", target_arch = "aarch64")
            ))
        );
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        let loader = Loader::new().with_deadlines(CallDeadlines::default());
        assert!(format!("{loader:?}").starts_with("Loader"));
        assert_eq!(loader.isolation(PluginKind::Wasm), Isolation::InProcess);
        assert_eq!(loader.isolation(PluginKind::Native), Isolation::Worker);
        assert_eq!(
            loader
                .start(PluginKind::Wasm, &store, PayloadHash::of(b"x"), &stills())
                .err(),
            Some(PluginError::NoExecutor(PluginKind::Wasm)),
            "no runtime given"
        );
    }

    fn started(id: &str) -> StartedPlugin {
        StartedPlugin {
            name: id.to_owned(),
            hash: PayloadHash::of(id.as_bytes()),
            trust: TrustLevel::UserWasm,
            isolation: Isolation::Worker,
            provider: SharedProvider::new(Registration {
                provider: fake(id, &[MediaClass::Still], MediaClass::Still),
                executor: Executor::Wasm,
                priority: 0,
            }),
        }
    }

    #[test]
    fn plugins_started_later_join_the_running_ones_in_id_order() {
        let first = RunningPlugins(vec![started("org.example.a"), started("org.example.c")]);
        let later = RunningPlugins(vec![started("org.example.b")]);
        let merged = first.clone().merged(later);
        let ids: Vec<_> = merged.plugins().iter().map(StartedPlugin::id).collect();
        assert_eq!(ids, ["org.example.a", "org.example.b", "org.example.c"]);
        assert!(merged.fingerprint().starts_with(&format!(
            "org.example.a@{}",
            PayloadHash::of(b"org.example.a")
        )));
        assert_eq!(
            first
                .clone()
                .merged(RunningPlugins::default())
                .fingerprint(),
            first.fingerprint()
        );
    }

    /// A store holding one payload, and its hash.
    fn stored(dir: &std::path::Path) -> (Store, PayloadHash) {
        let source = dir.join("plugin.wasm");
        std::fs::write(&source, b"\0asm not a component").unwrap();
        let store = Store::new(dir.join("store"));
        let hash = PayloadHash::of(b"\0asm not a component");
        store.admit(&source, hash, false).unwrap();
        (store, hash)
    }

    #[test]
    fn a_wasm_worker_loader_never_falls_back_to_running_in_process() {
        let dir = tempfile::tempdir().unwrap();
        let (store, hash) = stored(dir.path());
        for bound in [WorkerBound::Scope, WorkerBound::AddressSpace] {
            let loader = Loader::new().with_wasm_worker(dir.path().join("lt-wasm-worker"), bound);
            #[cfg(feature = "wasm")]
            let loader = loader.with_wasm(WasmRuntime::new(None).unwrap());
            assert_eq!(loader.isolation(PluginKind::Wasm), Isolation::Worker);
            assert!(format!("{loader:?}").contains("lt-wasm-worker"));
            let error = loader
                .start(PluginKind::Wasm, &store, hash, &stills())
                .err()
                .unwrap();
            if Loader::supports_wasm_worker() {
                // The missing helper fails the start; the runtime it also has
                // never compiles the component.
                let PluginError::Worker(message) = &error else {
                    panic!("{error}");
                };
                assert!(
                    message.starts_with("spawn failed: "),
                    "{bound:?}: {message}"
                );
            } else {
                assert_eq!(error, PluginError::NoExecutor(PluginKind::Wasm));
            }
        }
        let loader =
            Loader::new().with_wasm_worker(dir.path().join("lt-wasm-worker"), WorkerBound::Scope);
        // The approved copy is still read and re-hashed first.
        let missing = PayloadHash::of(b"missing");
        assert_eq!(
            loader
                .start(PluginKind::Wasm, &store, missing, &stills())
                .err(),
            Some(PluginError::Store(StoreError::Missing(missing)))
        );
    }

    #[test]
    fn a_missing_wasm_worker_is_reported_before_the_system_is_asked() {
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("lt-wasm-worker");
        let expected = if Loader::supports_wasm_worker() {
            format!("{} is not installed", helper.display())
        } else {
            "this build has no confined Wasm worker".to_owned()
        };
        // Either is a definite answer: the reader may run Wasm plugins in
        // its own process.
        let expected = WorkerProbeError::Unavailable(expected);
        assert_eq!(Loader::probe_wasm_worker(&helper), Err(expected.clone()));
        std::fs::create_dir(&helper).unwrap();
        assert_eq!(
            Loader::probe_wasm_worker_within(&helper, std::time::Duration::from_secs(1)),
            Err(expected),
            "a directory is no helper"
        );
    }
}
