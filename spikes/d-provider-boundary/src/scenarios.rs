//! The measured scenarios.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use conformance::{FAULT_GUEST, PNG_GUEST, fixtures};
use lt_fault::{FaultProvider, Mode};
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider, FrameBuf, OutputContract,
    ProviderError, Session,
};
use lt_format_host::source::{MemorySource, MeteredSource};
use lt_format_host::wasm::{GuestLimits, WasmConfig, WasmRuntime};
use lt_format_host::worker::{WorkerProvider, WorkerSpec};
use lt_heif::HeifProvider;
use lt_png::PngProvider;
use serde_json::{Value, json};

use crate::Workers;
use crate::report::Report;
use crate::stats::{micros, summarise};

const FULL: DecodeRequest = DecodeRequest {
    index: 0,
    target: DecodeTarget::Full,
};

/// The libheif fixture shared with `lt-heif`'s tests.
const HEIC: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../providers/lt-heif/tests/fixtures/gradient-512.heic"
);

/// How a provider executes in a measurement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Executor {
    /// Compiled in.
    Builtin,
    /// A Wasmtime component in this process.
    Wasm,
    /// The same Rust provider in a native worker process.
    Worker,
    /// The Wasm component inside a worker process.
    WasmInWorker,
}

impl Executor {
    const NAMES: [(Self, &'static str); 4] = [
        (Self::Builtin, "builtin"),
        (Self::Wasm, "wasm"),
        (Self::Worker, "worker"),
        (Self::WasmInWorker, "wasm_in_worker"),
    ];

    fn name(self) -> &'static str {
        Self::NAMES
            .iter()
            .find(|(executor, _)| *executor == self)
            .expect("every executor is named")
            .1
    }
}

/// Which provider code runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Code {
    /// `lt-png`.
    Png,
    /// `lt-fault`, whose `tile` mode writes a frame without decoding.
    Fault,
}

/// Errors that end a run.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// A provider failed where the scenario needs it to work.
    #[error("{0}: {1}")]
    Provider(&'static str, ProviderError),
    /// A worker or component did not start.
    #[error("{0}: {1}")]
    Start(&'static str, String),
    /// A cutoff scenario ended other than as expected.
    #[error("{0}: expected {1}, got {2}")]
    Unexpected(&'static str, String, String),
    /// The results file could not be written.
    #[error("writing results: {0}")]
    Io(#[from] std::io::Error),
}

fn worker_spec(program: &Path, executor: Executor) -> WorkerSpec {
    let mut spec = WorkerSpec::new(program.to_path_buf());
    if executor == Executor::WasmInWorker {
        // Wasmtime reserves gigabytes of address space per linear memory,
        // so an RLIMIT_AS cap stops instantiation, and it starts threads
        // before the worker could confine itself; see the report.
        spec.memory_bytes = None;
        spec.confine = false;
    }
    spec
}

fn provider(
    executor: Executor,
    code: Code,
    workers: &Workers,
    runtime: &Arc<WasmRuntime>,
) -> Result<Box<dyn FormatProvider>, RunError> {
    let start = |program: &PathBuf| {
        WorkerProvider::start(worker_spec(program, executor))
            .map(|worker| Box::new(worker) as Box<dyn FormatProvider>)
            .map_err(|error| RunError::Start("worker", error.to_string()))
    };
    match (executor, code) {
        (Executor::Builtin, Code::Png) => Ok(Box::new(PngProvider::default())),
        (Executor::Builtin, Code::Fault) => Ok(Box::new(FaultProvider::default())),
        (Executor::Wasm, code) => runtime
            .load(
                if code == Code::Png {
                    PNG_GUEST
                } else {
                    FAULT_GUEST
                },
                WasmConfig::default(),
            )
            .map(|wasm| Box::new(wasm) as Box<dyn FormatProvider>)
            .map_err(|error| RunError::Start("wasm", error.to_string())),
        (Executor::Worker, Code::Png) => start(&workers.png),
        (Executor::Worker, Code::Fault) => start(&workers.fault),
        (Executor::WasmInWorker, Code::Png) => start(&workers.wasm_png),
        (Executor::WasmInWorker, Code::Fault) => start(&workers.wasm_fault),
    }
}

fn memory(bytes: &Arc<[u8]>) -> Box<dyn ByteSource> {
    Box::new(MemorySource(Arc::clone(bytes)))
}

/// An open session and the contract its full decode must meet.
struct Opened {
    session: Box<dyn Session>,
    contract: OutputContract,
}

fn open(
    provider: &mut dyn FormatProvider,
    source: Box<dyn ByteSource>,
) -> Result<Opened, RunError> {
    let mut session = provider
        .open(source)
        .map_err(|error| RunError::Provider("open", error))?;
    let description = session
        .describe()
        .map_err(|error| RunError::Provider("describe", error))?;
    let contract = OutputContract::for_request(&description, 0, DecodeTarget::Full, u64::MAX)
        .map_err(|error| RunError::Provider("contract", error))?;
    Ok(Opened { session, contract })
}

/// One full decode into fresh host memory, timed to the committed frame.
fn timed_decode(opened: &mut Opened) -> Result<Duration, RunError> {
    let started = Instant::now();
    let mut buf = FrameBuf::new(opened.contract);
    opened
        .session
        .decode(&FULL, &mut buf)
        .map_err(|error| RunError::Provider("decode", error))?;
    buf.finish()
        .map_err(|error| RunError::Provider("finish", error))?;
    Ok(started.elapsed())
}

/// Interleaves `reference` and `subject` decodes and reports both
/// latencies and their per-pair difference.
fn paired(
    reference: &mut Opened,
    subject: &mut Opened,
    warmup: usize,
    samples: usize,
) -> Result<Value, RunError> {
    for _ in 0..warmup {
        timed_decode(reference)?;
        timed_decode(subject)?;
    }
    let mut ours = Vec::with_capacity(samples);
    let mut theirs = Vec::with_capacity(samples);
    for _ in 0..samples {
        ours.push(timed_decode(reference)?);
        theirs.push(timed_decode(subject)?);
    }
    let (ours, theirs) = (micros(&ours), micros(&theirs));
    let overhead: Vec<f64> = theirs
        .iter()
        .zip(&ours)
        .map(|(subject, reference)| subject - reference)
        .collect();
    Ok(json!({
        "reference": summarise(&ours),
        "subject": summarise(&theirs),
        "overhead": summarise(&overhead),
        "raw_reference_us": ours,
        "raw_subject_us": theirs,
    }))
}

/// Adapter overhead per 512 px tile: a real PNG tile, and a tile the fault
/// provider writes without decoding (pure crossing cost).
///
/// # Errors
///
/// Any provider or start failure.
pub fn tiles(
    workers: &Workers,
    runtime: &Arc<WasmRuntime>,
    samples: usize,
) -> Result<Value, RunError> {
    let png: Arc<[u8]> = fixtures::png(512, 512).into();
    let null: Arc<[u8]> = Mode::Tile.source().into();
    let mut result = serde_json::Map::new();
    for (code, name, bytes) in [
        (Code::Png, "png_512", &png),
        (Code::Fault, "null_512", &null),
    ] {
        let mut builtin = provider(Executor::Builtin, code, workers, runtime)?;
        let mut reference = open(builtin.as_mut(), memory(bytes))?;
        let mut executors = serde_json::Map::new();
        for executor in [Executor::Wasm, Executor::Worker, Executor::WasmInWorker] {
            let mut subject_provider = provider(executor, code, workers, runtime)?;
            let mut opens = Vec::new();
            for _ in 0..samples.div_ceil(10) {
                let started = Instant::now();
                open(subject_provider.as_mut(), memory(bytes))?;
                opens.push(started.elapsed());
            }
            let mut subject = open(subject_provider.as_mut(), memory(bytes))?;
            let mut measured = paired(&mut reference, &mut subject, 20, samples)?;
            measured["open_describe"] = json!(summarise(&micros(&opens)));
            executors.insert(executor.name().into(), measured);
        }
        result.insert(name.into(), Value::Object(executors));
    }
    Ok(Value::Object(result))
}

/// Megapixels per second decoding one large PNG, per executor.
///
/// # Errors
///
/// Any provider or start failure.
pub fn throughput(
    workers: &Workers,
    runtime: &Arc<WasmRuntime>,
    edge: u32,
    samples: usize,
) -> Result<Value, RunError> {
    let bytes: Arc<[u8]> = fixtures::png(edge, edge).into();
    let megapixels = f64::from(edge) * f64::from(edge) / 1e6;
    let mut result = serde_json::Map::new();
    result.insert("edge".into(), json!(edge));
    result.insert("png_bytes".into(), json!(bytes.len()));
    let mut builtin_rate = None;
    for (executor, name) in Executor::NAMES {
        let mut subject = provider(executor, Code::Png, workers, runtime)?;
        let mut opened = open(subject.as_mut(), memory(&bytes))?;
        timed_decode(&mut opened)?;
        let samples: Vec<Duration> = (0..samples)
            .map(|_| timed_decode(&mut opened))
            .collect::<Result<_, _>>()?;
        let summary = summarise(&micros(&samples));
        let rate = megapixels / (summary.p50_us / 1e6);
        let builtin = *builtin_rate.get_or_insert(rate);
        result.insert(
            name.into(),
            json!({"latency": summary, "megapixels_per_second": rate, "relative_to_builtin": rate / builtin}),
        );
    }
    Ok(Value::Object(result))
}

/// Compile and instantiate times with and without the precompile cache.
///
/// # Errors
///
/// A load failing.
pub fn reload(cache: &Path, samples: usize) -> Result<Value, RunError> {
    let loaded = |runtime: &Arc<WasmRuntime>| {
        runtime
            .load(PNG_GUEST, WasmConfig::default())
            .map(|provider| provider.load_report())
            .map_err(|error| RunError::Start("reload", error.to_string()))
    };
    let cold: Vec<_> = (0..samples.div_ceil(5))
        .map(|_| {
            WasmRuntime::new(None)
                .map_err(|error| RunError::Start("runtime", error.to_string()))
                .and_then(|runtime| loaded(&runtime))
        })
        .collect::<Result<_, _>>()?;
    let cached = WasmRuntime::new(Some(cache.to_path_buf()))
        .map_err(|error| RunError::Start("runtime", error.to_string()))?;
    let first = loaded(&cached)?;
    let warm: Vec<_> = (0..samples)
        .map(|_| loaded(&cached))
        .collect::<Result<_, _>>()?;
    let compile = |reports: &[lt_format_host::wasm::LoadReport]| {
        summarise(&micros(
            &reports
                .iter()
                .map(|report| report.compile)
                .collect::<Vec<_>>(),
        ))
    };
    let instantiate = |reports: &[lt_format_host::wasm::LoadReport]| {
        summarise(&micros(
            &reports
                .iter()
                .map(|report| report.instantiate)
                .collect::<Vec<_>>(),
        ))
    };
    Ok(json!({
        "component_bytes": PNG_GUEST.len(),
        "uncached_compile": compile(&cold),
        "first_cached_load_hit": first.cache_hit,
        "cache_hit_load": compile(&warm),
        "cache_hits": warm.iter().all(|report| report.cache_hit),
        "instantiate": instantiate(&warm),
    }))
}

/// `read_at` calls and bytes per session for open, describe and one decode.
///
/// # Errors
///
/// Any provider failure.
pub fn reads(workers: &Workers, runtime: &Arc<WasmRuntime>) -> Result<Value, RunError> {
    let mut result = serde_json::Map::new();
    for (name, bytes) in [
        ("png_512", fixtures::png(512, 512)),
        ("png_2048", fixtures::png(2048, 2048)),
    ] {
        let bytes: Arc<[u8]> = bytes.into();
        for executor in [Executor::Builtin, Executor::Wasm] {
            let mut subject = provider(executor, Code::Png, workers, runtime)?;
            let (source, meter) = MeteredSource::new(memory(&bytes), u64::MAX);
            let mut opened = open(subject.as_mut(), Box::new(source))?;
            let after_open = (meter.calls(), meter.bytes());
            timed_decode(&mut opened)?;
            result.insert(
                format!("{name}/{}", executor.name()),
                json!({
                    "file_bytes": bytes.len(),
                    "open_calls": after_open.0,
                    "open_bytes": after_open.1,
                    "total_calls": meter.calls(),
                    "total_bytes": meter.bytes(),
                    "amplification": meter.bytes() as f64 / bytes.len() as f64,
                }),
            );
        }
    }
    Ok(Value::Object(result))
}

/// One cutoff trial: time to the call's result, and the result.
type Trial<'a> = Box<dyn FnMut() -> Result<(Duration, Result<(), ProviderError>), RunError> + 'a>;

fn elapsed_error(
    call: impl FnOnce() -> Result<(), ProviderError>,
) -> (Duration, Result<(), ProviderError>) {
    let started = Instant::now();
    let result = call();
    (started.elapsed(), result)
}

fn decode_fault(provider: &mut dyn FormatProvider, mode: Mode) -> Result<(), ProviderError> {
    let bytes: Arc<[u8]> = mode.source().into();
    let mut session = provider.open(memory(&bytes))?;
    let description = session.describe()?;
    let mut buf = FrameBuf::new(OutputContract::for_request(
        &description,
        0,
        DecodeTarget::Full,
        u64::MAX,
    )?);
    session.decode(&FULL, &mut buf)?;
    buf.finish().map(drop)
}

/// Time from a runaway call to its typed error, and worker recovery times.
///
/// # Errors
///
/// A start failure, or a cutoff that returns the wrong result.
pub fn cutoffs(
    workers: &Workers,
    runtime: &Arc<WasmRuntime>,
    samples: usize,
) -> Result<Value, RunError> {
    let deadline = Duration::from_millis(100);
    let mut config = WasmConfig::default();
    config.deadlines.decode = deadline;
    let measure =
        |label: &'static str, count: usize, mut run: Trial<'_>, expected: ProviderError| {
            let mut times = Vec::with_capacity(count);
            for _ in 0..count {
                let (elapsed, result) = run()?;
                if result != Err(expected.clone()) {
                    return Err(RunError::Unexpected(
                        label,
                        format!("{expected:?}"),
                        format!("{result:?}"),
                    ));
                }
                times.push(elapsed);
            }
            Ok(summarise(&micros(&times)))
        };
    let deadline_hit = ProviderError::LimitExceeded(lt_format_api::Limit::Deadline);
    let load = || {
        runtime
            .load(FAULT_GUEST, config)
            .map_err(|error| RunError::Start("wasm", error.to_string()))
    };
    let wasm_loop = measure(
        "wasm loop",
        samples,
        Box::new(|| {
            let mut wasm = load()?;
            Ok(elapsed_error(|| decode_fault(&mut wasm, Mode::Loop)))
        }),
        deadline_hit.clone(),
    )?;
    let wasm_alloc = measure(
        "wasm alloc",
        samples,
        Box::new(|| {
            let mut wasm = load()?;
            Ok(elapsed_error(|| decode_fault(&mut wasm, Mode::Alloc)))
        }),
        ProviderError::LimitExceeded(lt_format_api::Limit::Memory),
    )?;
    let fault_spec = || {
        let mut spec = WorkerSpec::new(workers.fault.clone());
        spec.deadlines.decode = deadline;
        spec.backoff = vec![Duration::ZERO; 3];
        spec
    };
    let start = |spec: WorkerSpec| {
        WorkerProvider::start(spec).map_err(|error| RunError::Start("worker", error.to_string()))
    };
    let worker_hang = measure(
        "worker hang",
        samples,
        Box::new(|| {
            let mut worker = start(fault_spec())?;
            Ok(elapsed_error(|| decode_fault(&mut worker, Mode::Loop)))
        }),
        deadline_hit,
    )?;
    let worker_crash_recovery = measure(
        "worker crash",
        samples,
        Box::new(|| {
            let spec = fault_spec();
            let restart_timeout = spec.deadlines.start;
            let mut worker = start(spec)?;
            let crashed = decode_fault(&mut worker, Mode::Crash);
            let started = Instant::now();
            while worker.restart_pending() == Ok(true) && started.elapsed() < restart_timeout {
                std::thread::sleep(Duration::from_millis(1));
            }
            let probed = worker.probe(&Mode::Tile.source(), None);
            let elapsed = started.elapsed();
            match probed {
                Ok(verdict) if verdict.score > 0 => Ok((elapsed, crashed)),
                other => Err(RunError::Unexpected(
                    "probe after crash",
                    "a recognising probe".into(),
                    format!("{other:?}"),
                )),
            }
        }),
        ProviderError::WorkerGone,
    )?;
    let mut spawns = Vec::new();
    let mut confinement = None;
    for _ in 0..samples {
        let started = Instant::now();
        let worker = start(WorkerSpec::new(workers.png.clone()))?;
        spawns.push(started.elapsed());
        confinement = Some(worker.stats().confinement);
    }
    Ok(json!({
        "deadline_ms": deadline.as_millis(),
        "wasm_loop_to_error": wasm_loop,
        "wasm_over_allocation_to_error": wasm_alloc,
        "worker_hang_to_error": worker_hang,
        "worker_crash_then_probe": worker_crash_recovery,
        "worker_spawn_and_hello": summarise(&micros(&spawns)),
        "worker_confinement": confinement,
    }))
}

/// libheif in process against the confined libheif worker.
///
/// # Errors
///
/// Any provider or start failure.
pub fn heif(workers: &Workers, samples: usize) -> Result<Value, RunError> {
    let bytes: Arc<[u8]> = std::fs::read(HEIC)?.into();
    let mut in_process = HeifProvider::default();
    let mut reference = open(&mut in_process, memory(&bytes))?;
    let mut worker = WorkerProvider::start(WorkerSpec::new(workers.heif.clone()))
        .map_err(|error| RunError::Start("heif worker", error.to_string()))?;
    let confinement = worker.stats().confinement;
    let mut subject = open(&mut worker, memory(&bytes))?;
    let mut measured = paired(&mut reference, &mut subject, 5, samples)?;
    measured["confinement"] = json!(confinement);
    measured["libheif"] = json!(worker.info().version);
    Ok(measured)
}

/// The smallest instance, table and memory caps the PNG guest loads under.
///
/// # Errors
///
/// No tried cap loading.
pub fn limits(runtime: &Arc<WasmRuntime>) -> Result<Value, RunError> {
    let smallest = |set: fn(&mut GuestLimits, usize)| {
        (1..=16).find(|&cap| {
            let mut config = WasmConfig::default();
            set(&mut config.limits, cap);
            runtime.load(PNG_GUEST, config).is_ok()
        })
    };
    let instances = smallest(|limits, cap| limits.instances = cap);
    let tables = smallest(|limits, cap| limits.tables = cap);
    let memories = smallest(|limits, cap| limits.memories = cap);
    let mut wasm = runtime
        .load(PNG_GUEST, WasmConfig::default())
        .map_err(|error| RunError::Start("wasm", error.to_string()))?;
    let bytes: Arc<[u8]> = fixtures::png(2048, 2048).into();
    timed_decode(&mut open(&mut wasm, memory(&bytes))?)?;
    Ok(json!({
        "min_instances": instances,
        "min_tables": tables,
        "min_memories": memories,
        "peak_guest_memory_bytes_png_2048": wasm.stats().peak_memory,
    }))
}

fn environment() -> Value {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let cpu = read("/proc/cpuinfo")
        .lines()
        .find_map(|line| line.strip_prefix("model name\t: ").map(String::from));
    json!({
        "cpu": cpu,
        "threads": std::thread::available_parallelism().map(usize::from).ok(),
        "kernel": read("/proc/sys/kernel/osrelease").trim(),
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
    })
}

/// Sample counts and sizes for one run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Paired decodes per executor and tile workload.
    pub tiles: usize,
    /// Cached reloads.
    pub reloads: usize,
    /// Edge of the throughput PNG.
    pub throughput_edge: u32,
    /// Decodes per executor of the throughput PNG.
    pub throughput: usize,
    /// Paired HEIF decodes.
    pub heif: usize,
    /// Samples per cutoff scenario.
    pub cutoffs: usize,
}

impl Plan {
    /// The counts the spike D report uses, times `scale`.
    #[must_use]
    pub const fn full(scale: usize) -> Self {
        Self {
            tiles: 500 * scale,
            reloads: 20 * scale,
            throughput_edge: 4096,
            throughput: 7 * scale,
            heif: 100 * scale,
            cutoffs: 10 * scale,
        }
    }
}

/// Runs every scenario, recording each as it finishes.
///
/// # Errors
///
/// The first scenario or write that fails.
pub fn run_all(workers: &Workers, plan: Plan, output: &Path) -> Result<(), RunError> {
    let mut report = Report::create(output, environment())?;
    report.record("plan", json!(format!("{plan:?}")))?;
    let runtime =
        WasmRuntime::new(None).map_err(|error| RunError::Start("runtime", error.to_string()))?;
    let cache = output.with_extension("cwasm-cache");
    report.record("limits", limits(&runtime)?)?;
    report.record("reload", reload(&cache, plan.reloads)?)?;
    report.record("reads", reads(workers, &runtime)?)?;
    report.record("tiles", tiles(workers, &runtime, plan.tiles)?)?;
    report.record(
        "throughput",
        throughput(workers, &runtime, plan.throughput_edge, plan.throughput)?,
    )?;
    report.record("heif", heif(workers, plan.heif)?)?;
    report.record("cutoffs", cutoffs(workers, &runtime, plan.cutoffs)?)?;
    std::fs::remove_dir_all(&cache)?;
    Ok(())
}
