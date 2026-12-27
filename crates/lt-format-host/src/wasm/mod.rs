//! The `wasm-component` executor (PLAN §6.3).
//!
//! Only the `lt:format` world is linked: a component that imports anything
//! else (WASI filesystem, sockets, environment) fails to load with that
//! import named. Each instance has its own store with a memory cap, epoch
//! deadlines per call and a poison count; a trapped instance is dropped and
//! its sessions expire, and repeated poisons disable the provider.

mod convert;
#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub mod worker;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lt_format_api::{
    API_VERSION, ApiVersion, ByteSource, DecodeRequest, Description, FormatProvider, FrameSink,
    Level, ListPage, MAX_READ_BYTES, ProbeResult, ProviderError, ProviderInfo, Session,
};
use sha2::{Digest, Sha256};
use wasmtime::component::{Component, HasSelf, Linker, Resource, ResourceAny, ResourceTable};
use wasmtime::{Config, Engine, OptLevel, ResourceLimiter, Store, Trap, UpdateDeadline};

use crate::deadline::CallDeadlines;

mod bindings {
    wasmtime::component::bindgen!({
        path: "../../wit/lt-format@1",
        world: "format-provider",
        with: {
            "lt:format/source.byte-source": super::HostSource,
            "lt:format/output.frame-sink": super::HostSink,
        },
    });
}

use bindings::lt::format::{log, output, source, types as wit};

/// The epoch interval: how often a running guest checks its wall-clock
/// deadline.
pub const EPOCH_TICK: Duration = Duration::from_millis(10);

/// The only interfaces a provider component may import.
const ALLOWED_IMPORTS: [&str; 4] = [
    "lt:format/types",
    "lt:format/source",
    "lt:format/output",
    "lt:format/log",
];

/// The interface every provider component exports.
const PROVIDER_EXPORT: &str = "lt:format/provider";

/// Log lines kept per call, lines kept until taken, and bytes per line.
const LOG_LINES_PER_CALL: usize = 50;
const LOG_LINES_KEPT: usize = 256;
const LOG_LINE_BYTES: usize = 8 << 10;

/// Per-instance resource caps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestLimits {
    /// Linear-memory bytes per instance.
    pub memory_bytes: usize,
    /// Elements per table.
    pub table_elements: usize,
    /// Core instances one component may create.
    pub instances: usize,
    /// Tables one component may create.
    pub tables: usize,
    /// Memories one component may create.
    pub memories: usize,
}

impl Default for GuestLimits {
    /// PLAN §6.3: 256 MiB. A `wit-component` Rust guest needs more than the
    /// planned one instance and one table; spike D measured the shim and
    /// fixup modules it adds.
    fn default() -> Self {
        Self {
            memory_bytes: 256 << 20,
            table_elements: 10_000,
            instances: 4,
            tables: 4,
            memories: 1,
        }
    }
}

/// Everything that configures one loaded provider.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WasmConfig {
    /// Resource caps.
    pub limits: GuestLimits,
    /// Per-call deadlines.
    pub deadlines: CallDeadlines,
}

/// Poisons after which a provider is disabled for the session (PLAN §6.3).
pub const POISON_LIMIT: u32 = 3;

/// Why a component did not load.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// Compilation or the precompile cache failed.
    #[error("compile failed: {0}")]
    Compile(String),
    /// The component imports something outside `lt:format`.
    #[error("forbidden import {0}")]
    ForbiddenImport(String),
    /// The component does not export `lt:format/provider`.
    #[error("missing export {PROVIDER_EXPORT}")]
    MissingExport,
    /// The component targets an incompatible API version.
    #[error("{name} is incompatible with host API {}.{}", .host.major, .host.minor)]
    IncompatibleApi {
        /// The offending import or export.
        name: String,
        /// The host's version.
        host: ApiVersion,
    },
    /// Instantiation or the `info` call failed.
    #[error("instantiation failed: {0}")]
    Instantiate(ProviderError),
}

/// How a load went, for reload measurements.
#[derive(Clone, Copy, Debug)]
pub struct LoadReport {
    /// Whether the precompiled artifact came from the cache.
    pub cache_hit: bool,
    /// Compile or cache-load time.
    pub compile: Duration,
    /// First instantiation plus the `info` call.
    pub instantiate: Duration,
}

/// Counters a host reads for conformance and measurement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InstanceStats {
    /// Host imports the guest called since load.
    pub import_calls: u64,
    /// Instances created since load.
    pub instantiations: u64,
    /// Instances dropped after a trap.
    pub poisons: u32,
    /// The largest linear memory any instance requested.
    pub peak_memory: usize,
}

/// Shares one engine, epoch ticker and compile cache across providers.
pub struct WasmRuntime {
    engine: Engine,
    ticker: Arc<Ticker>,
    thread: Option<JoinHandle<()>>,
    cache_dir: Option<PathBuf>,
}

impl std::fmt::Debug for WasmRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WasmRuntime")
            .field("cache_dir", &self.cache_dir)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Ticker {
    state: Mutex<TickerState>,
    wake: Condvar,
}

#[derive(Default)]
struct TickerState {
    active: usize,
    stop: bool,
}

impl Ticker {
    fn lock(&self) -> MutexGuard<'_, TickerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ticks only while a guest call is in flight, so an idle reader keeps
    /// no timer (PLAN §12).
    fn run(&self, engine: &Engine) {
        loop {
            {
                let state = self.lock();
                let state = self
                    .wake
                    .wait_while(state, |state| state.active == 0 && !state.stop)
                    .unwrap_or_else(PoisonError::into_inner);
                if state.stop {
                    return;
                }
            }
            std::thread::sleep(EPOCH_TICK);
            engine.increment_epoch();
        }
    }
}

struct ActiveCall<'a>(&'a Ticker);

impl<'a> ActiveCall<'a> {
    fn new(ticker: &'a Ticker) -> Self {
        ticker.lock().active += 1;
        ticker.wake.notify_all();
        Self(ticker)
    }
}

impl Drop for ActiveCall<'_> {
    fn drop(&mut self) {
        self.0.lock().active -= 1;
    }
}

impl WasmRuntime {
    /// Creates an engine with epoch interruption and, when `cache_dir` is
    /// set, a precompile cache keyed by the component hash and the engine's
    /// compatibility hash (which covers the Wasmtime version).
    ///
    /// The cache directory must be private to the application: artifacts
    /// there are native code loaded without validation.
    ///
    /// # Errors
    ///
    /// [`LoadError::Compile`] when the engine cannot be configured.
    pub fn new(cache_dir: Option<PathBuf>) -> Result<Arc<Self>, LoadError> {
        Self::configured(cache_dir, true, |_| {})
    }

    fn configured(
        cache_dir: Option<PathBuf>,
        memory_init_cow: bool,
        tune: impl FnOnce(&mut Config),
    ) -> Result<Arc<Self>, LoadError> {
        let mut config = Config::new();
        config.epoch_interruption(true);
        config.wasm_component_model(true);
        config.cranelift_opt_level(OptLevel::Speed);
        config.memory_init_cow(memory_init_cow);
        tune(&mut config);
        let engine = Engine::new(&config).map_err(|error| LoadError::Compile(error.to_string()))?;
        let ticker = Arc::new(Ticker::default());
        let thread = {
            let (engine, ticker) = (engine.clone(), Arc::clone(&ticker));
            std::thread::Builder::new()
                .name("lt-wasm-epoch".into())
                .spawn(move || ticker.run(&engine))
                .map_err(|error| LoadError::Compile(error.to_string()))?
        };
        Ok(Arc::new(Self {
            engine,
            ticker,
            thread: Some(thread),
            cache_dir,
        }))
    }

    /// Validates, compiles (or loads from cache) and instantiates `wasm`.
    ///
    /// # Errors
    ///
    /// The [`LoadError`] naming what failed.
    pub fn load(
        self: &Arc<Self>,
        wasm: &[u8],
        config: WasmConfig,
    ) -> Result<WasmProvider, LoadError> {
        let started = Instant::now();
        let (component, cache_hit) = self.compile(wasm)?;
        let compile = started.elapsed();
        check_world(&self.engine, &component)?;
        let mut linker = Linker::new(&self.engine);
        bindings::FormatProvider::add_to_linker::<State, HasSelf<State>>(&mut linker, |state| {
            state
        })
        .map_err(|error| LoadError::Compile(error.to_string()))?;
        let started = Instant::now();
        let mut instance = Instance {
            runtime: Arc::clone(self),
            component,
            linker,
            config,
            live: None,
            generation: 0,
            stats: InstanceStats::default(),
        };
        let info = instance
            .call(config.deadlines.probe, |live| {
                live.bindings
                    .lt_format_provider()
                    .call_info(&mut live.store)
            })
            .map(convert::info)
            .map_err(LoadError::Instantiate)?;
        Ok(WasmProvider {
            inner: Arc::new(Mutex::new(instance)),
            info,
            report: LoadReport {
                cache_hit,
                compile,
                instantiate: started.elapsed(),
            },
        })
    }

    /// Compiles `wasm` and checks its imports and exports against the
    /// `lt:format` world, without instantiating it: none of its code runs.
    ///
    /// # Errors
    ///
    /// The [`LoadError`] naming what failed.
    pub fn check(&self, wasm: &[u8]) -> Result<(), LoadError> {
        let (component, _) = self.compile(wasm)?;
        check_world(&self.engine, &component)
    }

    fn compile(&self, wasm: &[u8]) -> Result<(Component, bool), LoadError> {
        // The alternate form keeps the cause, such as the OS error behind a failed open.
        let failed = |error: wasmtime::Error| LoadError::Compile(format!("{error:#}"));
        let io = |error: std::io::Error| LoadError::Compile(error.to_string());
        let Some(dir) = &self.cache_dir else {
            return Ok((Component::new(&self.engine, wasm).map_err(failed)?, false));
        };
        let mut engine_hash = DefaultHasher::new();
        self.engine
            .precompile_compatibility_hash()
            .hash(&mut engine_hash);
        let digest = Sha256::digest(wasm);
        let name = format!("{}-{:016x}.cwasm", hex(&digest), engine_hash.finish());
        let path = dir.join(name);
        let cache_hit = path.is_file();
        if !cache_hit {
            let artifact = self.engine.precompile_component(wasm).map_err(failed)?;
            std::fs::create_dir_all(dir).map_err(io)?;
            // A uniquely named temporary file renamed into place keeps
            // concurrent loads of one component from sharing a partial file.
            let mut partial = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
            std::io::Write::write_all(&mut partial, &artifact).map_err(io)?;
            // A concurrent load may have placed the same artifact first, and
            // Windows cannot replace a file another loader has open. The
            // name fixes the content, so a copy already in place serves.
            if let Err(error) = partial.persist(&path)
                && !path.is_file()
            {
                return Err(io(error.error));
            }
        }
        // Wasmtime opens the file on Windows sharing it only with readers,
        // which fails while the load that placed it still has its writing or
        // renaming handle open. An ordinary read shares with those handles.
        #[cfg(windows)]
        let artifact = std::fs::read(&path).map_err(io)?;
        // SAFETY: the file is named by the SHA-256 of the component it was
        // compiled from and the engine compatibility hash, and lives in the
        // application's private cache, which only this function writes, each
        // file whole by rename.
        #[cfg(windows)]
        let component = unsafe { Component::deserialize(&self.engine, &artifact) };
        // SAFETY: as above.
        #[cfg(not(windows))]
        let component = unsafe { Component::deserialize_file(&self.engine, &path) };
        let component = component.map_err(failed)?;
        Ok((component, cache_hit))
    }
}

impl Drop for WasmRuntime {
    fn drop(&mut self) {
        self.ticker.lock().stop = true;
        self.ticker.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap_or_else(|panic| resume_unwind(panic));
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_version(name: &str) -> Option<(&str, ApiVersion)> {
    let (interface, version) = name.split_once('@')?;
    let mut parts = version.split('.').map(str::parse::<u32>);
    let (Some(Ok(major)), Some(Ok(minor)), Some(Ok(_patch)), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    Some((interface, ApiVersion { major, minor }))
}

fn check_world(engine: &Engine, component: &Component) -> Result<(), LoadError> {
    let incompatible = |name: &str| LoadError::IncompatibleApi {
        name: name.into(),
        host: API_VERSION,
    };
    let ty = component.component_type();
    for (name, _) in ty.imports(engine) {
        let Some((interface, version)) =
            parse_version(name).filter(|(interface, _)| ALLOWED_IMPORTS.contains(interface))
        else {
            return Err(LoadError::ForbiddenImport(name.into()));
        };
        if !version.loads_on(API_VERSION) {
            return Err(incompatible(&format!(
                "{interface}@{}.{}",
                version.major, version.minor
            )));
        }
    }
    let mut exported = false;
    for (name, _) in ty.exports(engine) {
        if let Some((PROVIDER_EXPORT, version)) = parse_version(name) {
            if !version.loads_on(API_VERSION) {
                return Err(incompatible(name));
            }
            exported = true;
        }
    }
    if exported {
        Ok(())
    } else {
        Err(LoadError::MissingExport)
    }
}

/// The host side of `byte-source`.
pub struct HostSource(Box<dyn ByteSource>);

/// The host side of `frame-sink`; the sink itself lives in [`SinkSlot`] for
/// the duration of one `decode` call.
pub struct HostSink;

/// A lifetime-erased pointer to the caller's sink during one `decode`.
struct SinkSlot(Option<NonNull<dyn FrameSink>>);

// SAFETY: the slot is filled only inside `Instance::decode`, which runs the
// guest synchronously on the calling thread, and is emptied before that
// function returns or unwinds. The pointer is never dereferenced elsewhere.
unsafe impl Send for SinkSlot {}

#[derive(Debug, thiserror::Error)]
#[error("guest memory request of {desired} bytes exceeds {limit}")]
struct MemoryCap {
    desired: usize,
    limit: usize,
}

struct GuestLimiter {
    limits: GuestLimits,
    peak_memory: usize,
}

impl ResourceLimiter for GuestLimiter {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.limits.memory_bytes {
            return Err(MemoryCap {
                desired,
                limit: self.limits.memory_bytes,
            }
            .into());
        }
        self.peak_memory = self.peak_memory.max(desired);
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(desired <= self.limits.table_elements)
    }

    fn instances(&self) -> usize {
        self.limits.instances
    }

    fn tables(&self) -> usize {
        self.limits.tables
    }

    fn memories(&self) -> usize {
        self.limits.memories
    }
}

/// Store data for one instance.
pub struct State {
    table: ResourceTable,
    limiter: GuestLimiter,
    sink: SinkSlot,
    imports: u64,
    logs: std::collections::VecDeque<(Level, String)>,
    logs_this_call: usize,
    /// When the guest call in flight must stop.
    deadline: Option<Instant>,
}

/// What a guest whose epoch deadline fired does next: stop once the
/// wall-clock deadline has passed, otherwise run one more tick. Ticks only
/// schedule the check, so a slow or coalesced ticker never stretches a
/// deadline beyond one late tick, and a cutoff never lands early. Every guest
/// entry sets a deadline first, so a guest running with none is stopped.
fn on_epoch(deadline: Option<Instant>, now: Instant) -> UpdateDeadline {
    match deadline {
        Some(deadline) if now < deadline => UpdateDeadline::Continue(1),
        _ => UpdateDeadline::Interrupt,
    }
}

impl State {
    fn sink(&mut self) -> Result<&mut dyn FrameSink, wit::ProviderError> {
        let Some(mut sink) = self.sink.0 else {
            return Err(wit::ProviderError::OutputRejected(
                "frame sink used outside decode".into(),
            ));
        };
        // SAFETY: see `SinkSlot`; the pointee outlives the decode call this
        // import runs inside.
        Ok(unsafe { sink.as_mut() })
    }
}

impl wit::Host for State {}
impl source::Host for State {}
impl output::Host for State {}

impl log::Host for State {
    fn log(&mut self, level: log::Level, mut message: String) {
        self.imports += 1;
        if self.logs_this_call >= LOG_LINES_PER_CALL {
            return;
        }
        self.logs_this_call += 1;
        if message.len() > LOG_LINE_BYTES {
            let cut = (0..=LOG_LINE_BYTES)
                .rev()
                .find(|&index| message.is_char_boundary(index))
                .unwrap_or(0);
            message.truncate(cut);
        }
        if self.logs.len() == LOG_LINES_KEPT {
            self.logs.pop_front();
        }
        self.logs.push_back((convert::level(level), message));
    }
}

impl source::HostByteSource for State {
    fn len(&mut self, source: Resource<HostSource>) -> Option<u64> {
        self.imports += 1;
        self.table
            .get(&source)
            .ok()
            .and_then(|source| source.0.len())
    }

    fn read_at(
        &mut self,
        source: Resource<HostSource>,
        offset: u64,
        len: u32,
    ) -> Result<Vec<u8>, wit::ReadError> {
        self.imports += 1;
        if len > MAX_READ_BYTES {
            return Err(wit::ReadError::TooLarge);
        }
        let source = self
            .table
            .get(&source)
            .map_err(|error| wit::ReadError::Io(error.to_string()))?;
        let mut buf = vec![0; len as usize];
        let read = source
            .0
            .read_at(offset, &mut buf)
            .map_err(convert::read_error)?;
        buf.truncate(read);
        Ok(buf)
    }

    fn drop(&mut self, source: Resource<HostSource>) -> wasmtime::Result<()> {
        self.table.delete(source)?;
        Ok(())
    }
}

impl output::HostFrameSink for State {
    fn reserve(
        &mut self,
        _sink: Resource<HostSink>,
        shape: wit::FrameShape,
    ) -> Result<(), wit::ProviderError> {
        self.imports += 1;
        self.sink()?
            .reserve(convert::shape(shape))
            .map_err(convert::error_into)
    }

    fn write_rows(
        &mut self,
        _sink: Resource<HostSink>,
        first_row: u32,
        pixels: Vec<u8>,
    ) -> Result<(), wit::ProviderError> {
        self.imports += 1;
        self.sink()?
            .write_rows(first_row, &pixels)
            .map_err(convert::error_into)
    }

    fn commit(&mut self, _sink: Resource<HostSink>) -> Result<(), wit::ProviderError> {
        self.imports += 1;
        self.sink()?.commit().map_err(convert::error_into)
    }

    fn drop(&mut self, sink: Resource<HostSink>) -> wasmtime::Result<()> {
        self.table.delete(sink)?;
        Ok(())
    }
}

struct Live {
    store: Store<State>,
    bindings: bindings::FormatProvider,
}

struct Instance {
    runtime: Arc<WasmRuntime>,
    component: Component,
    linker: Linker<State>,
    config: WasmConfig,
    live: Option<Live>,
    generation: u64,
    stats: InstanceStats,
}

impl Instance {
    fn live(&mut self) -> Result<&mut Live, ProviderError> {
        if self.stats.poisons >= POISON_LIMIT {
            return Err(ProviderError::WorkerGone);
        }
        if self.live.is_none() {
            let state = State {
                table: ResourceTable::new(),
                limiter: GuestLimiter {
                    limits: self.config.limits,
                    peak_memory: 0,
                },
                sink: SinkSlot(None),
                imports: 0,
                logs: std::collections::VecDeque::new(),
                logs_this_call: 0,
                deadline: Some(Instant::now() + self.config.deadlines.open),
            };
            let mut store = Store::new(&self.runtime.engine, state);
            store.limiter(|state| &mut state.limiter);
            store.epoch_deadline_callback(|state| {
                Ok(on_epoch(state.data().deadline, Instant::now()))
            });
            store.set_epoch_deadline(1);
            let bindings = {
                let _active = ActiveCall::new(&self.runtime.ticker);
                bindings::FormatProvider::instantiate(&mut store, &self.component, &self.linker)
            };
            let bindings = match bindings {
                Ok(bindings) => bindings,
                Err(error) => {
                    self.stats.poisons += 1;
                    return Err(classify(&error));
                }
            };
            self.generation += 1;
            self.stats.instantiations += 1;
            self.live = Some(Live { store, bindings });
        }
        Ok(self.live.as_mut().expect("instantiated above"))
    }

    /// Runs one guest call under `deadline`; a trap poisons the instance.
    fn call<R>(
        &mut self,
        deadline: Duration,
        call: impl FnOnce(&mut Live) -> wasmtime::Result<R>,
    ) -> Result<R, ProviderError> {
        let runtime = Arc::clone(&self.runtime);
        let live = self.live()?;
        live.store.data_mut().deadline = Some(Instant::now() + deadline);
        live.store.set_epoch_deadline(1);
        live.store.data_mut().logs_this_call = 0;
        let imports_before = live.store.data().imports;
        let result = {
            let _active = ActiveCall::new(&runtime.ticker);
            call(live)
        };
        live.store.data_mut().deadline = None;
        let (imports, peak_memory) = (
            live.store.data().imports,
            live.store.data().limiter.peak_memory,
        );
        self.stats.import_calls += imports - imports_before;
        self.stats.peak_memory = self.stats.peak_memory.max(peak_memory);
        result.map_err(|error| {
            self.live = None;
            self.stats.poisons += 1;
            classify(&error)
        })
    }

    fn session(&mut self, generation: u64) -> Result<(), ProviderError> {
        if generation == self.generation && self.live.is_some() {
            Ok(())
        } else {
            Err(ProviderError::SessionExpired)
        }
    }
}

fn classify(error: &wasmtime::Error) -> ProviderError {
    if error.downcast_ref::<Trap>() == Some(&Trap::Interrupt) {
        ProviderError::LimitExceeded(lt_format_api::Limit::Deadline)
    } else if error.downcast_ref::<MemoryCap>().is_some() {
        ProviderError::LimitExceeded(lt_format_api::Limit::Memory)
    } else {
        ProviderError::WorkerGone
    }
}

/// A provider running as a Wasmtime component in this process.
pub struct WasmProvider {
    inner: Arc<Mutex<Instance>>,
    info: ProviderInfo,
    report: LoadReport,
}

impl std::fmt::Debug for WasmProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WasmProvider")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

fn lock(inner: &Mutex<Instance>) -> MutexGuard<'_, Instance> {
    inner.lock().unwrap_or_else(PoisonError::into_inner)
}

impl WasmProvider {
    /// How the load went.
    #[must_use]
    pub const fn load_report(&self) -> LoadReport {
        self.report
    }

    /// Counters since load.
    #[must_use]
    pub fn stats(&self) -> InstanceStats {
        lock(&self.inner).stats
    }

    /// Takes the log lines kept so far.
    #[must_use]
    pub fn take_logs(&self) -> Vec<(Level, String)> {
        lock(&self.inner)
            .live
            .as_mut()
            .map(|live| live.store.data_mut().logs.drain(..).collect())
            .unwrap_or_default()
    }
}

impl FormatProvider for WasmProvider {
    fn info(&self) -> &ProviderInfo {
        &self.info
    }

    fn probe(
        &mut self,
        head: &[u8],
        name_hint: Option<&str>,
    ) -> Result<ProbeResult, ProviderError> {
        let mut instance = lock(&self.inner);
        let deadline = instance.config.deadlines.probe;
        instance
            .call(deadline, |live| {
                live.bindings
                    .lt_format_provider()
                    .call_probe(&mut live.store, head, name_hint)
            })
            .map(convert::probe)
    }

    fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        let mut instance = lock(&self.inner);
        let deadline = instance.config.deadlines.open;
        let handle = instance.call(deadline, |live| {
            let source = live.store.data_mut().table.push(HostSource(source))?;
            live.bindings
                .lt_format_provider()
                .call_open(&mut live.store, source)
        })?;
        let handle = handle.map_err(convert::error_from)?;
        Ok(Box::new(WasmSession {
            inner: Arc::clone(&self.inner),
            handle,
            generation: instance.generation,
        }))
    }
}

struct WasmSession {
    inner: Arc<Mutex<Instance>>,
    handle: ResourceAny,
    generation: u64,
}

impl Session for WasmSession {
    fn describe(&mut self) -> Result<Description, ProviderError> {
        let handle = self.handle;
        let mut instance = lock(&self.inner);
        instance.session(self.generation)?;
        let deadline = instance.config.deadlines.open;
        let description = instance.call(deadline, |live| {
            live.bindings
                .lt_format_provider()
                .session()
                .call_describe(&mut live.store, handle)
        })?;
        description
            .map(convert::description)
            .map_err(convert::error_from)?
            .checked()
    }

    fn decode(
        &mut self,
        request: &DecodeRequest,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        let handle = self.handle;
        let mut instance = lock(&self.inner);
        instance.session(self.generation)?;
        let deadline = instance.config.deadlines.decode;
        let request = convert::request(request);
        // SAFETY: only the lifetime is erased; `SinkSlot` documents why the
        // pointer never outlives this call.
        let erased: NonNull<dyn FrameSink> = unsafe { std::mem::transmute(NonNull::from(sink)) };
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            instance.call(deadline, |live| {
                live.store.data_mut().sink = SinkSlot(Some(erased));
                let sink = live.store.data_mut().table.push(HostSink)?;
                let result = live.bindings.lt_format_provider().session().call_decode(
                    &mut live.store,
                    handle,
                    request,
                    Resource::new_borrow(sink.rep()),
                );
                live.store.data_mut().sink = SinkSlot(None);
                live.store.data_mut().table.delete(sink)?;
                result
            })
        }));
        if let Some(live) = instance.live.as_mut() {
            live.store.data_mut().sink = SinkSlot(None);
        }
        match outcome {
            Ok(result) => result?.map_err(convert::error_from),
            Err(panic) => resume_unwind(panic),
        }
    }

    fn list(&mut self, cursor: u64, limit: u32) -> Result<ListPage, ProviderError> {
        let handle = self.handle;
        let mut instance = lock(&self.inner);
        instance.session(self.generation)?;
        let deadline = instance.config.deadlines.list;
        let page = instance.call(deadline, |live| {
            live.bindings.lt_format_provider().session().call_list(
                &mut live.store,
                handle,
                cursor,
                limit,
            )
        })?;
        page.map(convert::page)
            .map_err(convert::error_from)?
            .checked(cursor, limit)
    }

    fn read_member(&mut self, token: u64, max_bytes: u32) -> Result<Vec<u8>, ProviderError> {
        let handle = self.handle;
        let mut instance = lock(&self.inner);
        instance.session(self.generation)?;
        let deadline = instance.config.deadlines.open;
        instance.call(deadline, |live| {
            let provider = live.bindings.lt_format_provider();
            let child =
                provider
                    .session()
                    .call_open_member(&mut live.store, handle, token, max_bytes)?;
            let child = match child {
                Ok(child) => child,
                Err(error) => return Ok(Err(convert::error_from(error))),
            };
            let source = provider.member_byte_source();
            let len = source.call_len(&mut live.store, child)?;
            let bytes = collect_member(len, max_bytes, |offset, len| {
                source.call_read_at(&mut live.store, child, offset, len)
            })?;
            child.resource_drop(&mut live.store)?;
            Ok(bytes)
        })?
    }
}

fn collect_member(
    len: u64,
    max_bytes: u32,
    mut read: impl FnMut(u64, u32) -> wasmtime::Result<Result<Vec<u8>, wit::ReadError>>,
) -> wasmtime::Result<Result<Vec<u8>, ProviderError>> {
    let Some(len) = u32::try_from(len).ok().filter(|&len| len <= max_bytes) else {
        return Ok(Err(ProviderError::LimitExceeded(
            lt_format_api::Limit::OutputBytes,
        )));
    };
    let mut bytes = Vec::new();
    let mut offset = 0;
    while offset < len {
        let requested = (len - offset).min(MAX_READ_BYTES);
        let chunk = match read(u64::from(offset), requested)? {
            Ok(chunk) => chunk,
            Err(error) => return Ok(Err(convert::read_error_from(error).into())),
        };
        if chunk.len() != requested as usize {
            return Ok(Err(ProviderError::OutputRejected(
                "member read disagrees with its length".into(),
            )));
        }
        bytes.extend(chunk);
        offset += requested;
    }
    Ok(Ok(bytes))
}

impl Drop for WasmSession {
    fn drop(&mut self) {
        let handle = self.handle;
        let mut instance = lock(&self.inner);
        if instance.session(self.generation).is_err() {
            return;
        }
        let deadline = instance.config.deadlines.open;
        // A destructor that traps poisons the instance like any other call;
        // there is no caller left to report it to.
        let _ = instance.call(deadline, |live| handle.resource_drop(&mut live.store));
    }
}

#[cfg(test)]
mod tests;
