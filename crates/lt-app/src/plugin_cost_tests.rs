//! What an enabled plugin costs the pages it never opens (#336).
//!
//! Every enabled still-image plugin is probed for each page a registry
//! opens, whatever the page's extension, and all registries share one
//! instance behind one lock. Three measurements, each with and without a
//! plugin:
//!
//! - the reader opening a JPEG CBZ and turning its pages, with the SDK's
//!   starter plugin (`org.example.netpbm`, a Wasm component) running or not,
//!   in ABBA order so drift lands on both. A test binary has no confined
//!   Wasm worker beside it, so the reader runs the plugin in process;
//! - one probe round, the per-decode registry and `Registry::candidates`, on
//!   a full probe head of a JPEG page, also in ABBA order: with the plugin
//!   in process, and again in the confined Wasm worker when the build made
//!   `lt-wasm-worker` and the system can run it;
//! - probe rounds on as many threads as the decode scheduler runs, with no
//!   plugin, then with one shared plugin that takes a millisecond to answer
//!   each probe, then that plugin on one thread.
//!
//! The CI-scale run proves the harness. Numbers come from a release build,
//! with the worker built first:
//! `cargo build --release -p lt-format-host --bin lt-wasm-worker` and
//! `cargo nextest run --release -p lt-app --run-ignored only --no-capture plugin_cost`.

use std::path::{Path, PathBuf};
use std::sync::Barrier;
use std::time::{Duration, Instant};

use gpui_kit::TestAppContext;
use lt_command::CommandId;
use lt_format_api::{
    AccessClass, ByteSource, FormatProvider, MAX_PROBE_HEAD, MediaClass, ProbeResult,
    ProviderError, ProviderInfo, Session,
};
use lt_format_host::plugins::{Isolation, Loader, WorkerBound};
use lt_format_host::registry::{Executor, Registration, SharedProvider};
use lt_format_host::still::StillPolicy;
use lt_sched::still::Limits;
use lt_ui::reader::probe::InputKind;

use crate::book_open::ReaderLaunch;
use crate::plugins::tests::{Home, isolation};
use crate::reader_benchmark_tests::{Bench, jpeg_book, jpeg_page};
use crate::{StillProviders, stills_with};

/// How long the slow plugin takes to decline each probe.
const SLOW_PROBE: Duration = Duration::from_millis(1);

/// A plugin that declines every page after `SLOW_PROBE`.
struct SlowProbe(ProviderInfo);

impl FormatProvider for SlowProbe {
    fn info(&self) -> &ProviderInfo {
        &self.0
    }

    fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        std::thread::sleep(SLOW_PROBE);
        Ok(ProbeResult {
            score: 0,
            media: MediaClass::Still,
            access: AccessClass::Random,
        })
    }

    fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        Err(ProviderError::Unsupported)
    }
}

fn slow_plugin() -> SharedProvider {
    SharedProvider::new(Registration {
        provider: Box::new(SlowProbe(ProviderInfo {
            id: "org.example.slow-probe".into(),
            version: "1".into(),
            media: vec![MediaClass::Still],
            extensions: vec!["slow".into()],
        })),
        executor: Executor::Wasm,
        priority: 0,
    })
}

/// A profile with the SDK's starter plugin enabled.
fn starter_profile() -> Home {
    let home = Home::new();
    home.drop_starter(conformance::STARTER_GUEST, "");
    home.enable();
    home
}

/// The open's and each turn's time to readable and to full resolution.
struct Reading {
    open: (Duration, Duration),
    turns: Vec<(Duration, Duration)>,
}

/// Opens `book` in the reader, then turns `turns` pages, waiting for each
/// to reach full resolution before the next.
fn read(book: &Path, launch: ReaderLaunch, turns: usize) -> Reading {
    let mut app = TestAppContext::single();
    let mut bench = Bench::open(&mut app, book.to_owned(), launch);
    bench.until(&mut app, |bench| !bench.sampler.samples.is_empty());
    for turn in 1..=turns {
        bench.dispatch(&mut app, CommandId::NextPage);
        bench.until(&mut app, |bench| bench.sampler.samples.len() > turn);
    }
    app.update(|cx| cx.shutdown());
    let mut samples = bench.sampler.samples.iter().map(|sample| {
        let full = sample.full.expect("each page reaches full resolution");
        (sample.kind, (sample.readable, full))
    });
    let (kind, open) = samples.next().unwrap();
    assert_eq!(kind, InputKind::Open);
    let turns = samples
        .map(|(kind, times)| {
            assert_eq!(kind, InputKind::Turn);
            times
        })
        .collect();
    Reading { open, turns }
}

/// One probe round as a page decode runs it: the registry, then every
/// provider's verdict on the head.
fn probe_round(
    providers: &StillProviders,
    shared: Option<&SharedProvider>,
    head: &[u8],
) -> Duration {
    let start = Instant::now();
    let mut registry = stills_with(StillPolicy::default(), providers);
    if let Some(shared) = shared {
        registry.register_shared(shared).unwrap();
    }
    let candidates = registry.candidates(head, Some("001.jpg"));
    let elapsed = start.elapsed();
    assert!(
        candidates.first().is_some_and(|first| !first.plugin),
        "a built-in opens the JPEG: {candidates:?}"
    );
    elapsed
}

/// Times `rounds` probe rounds with only the built-ins and as many with
/// `plugin` too, in ABBA order, and prints what the plugin adds.
fn probe_rounds(name: &str, plugin: &StillProviders, head: &[u8], rounds: usize) {
    let builtin = StillProviders::builtin(false);
    let mut times = [Vec::new(), Vec::new()];
    for round in 0..rounds * 2 {
        let with = with_plugin(round);
        let providers = if with { plugin } else { &builtin };
        times[usize::from(with)].push(probe_round(providers, None, head));
    }
    let [without, with] = times;
    let without = report("built-ins", without);
    let with = report(&format!("+ {name}"), with);
    added(without, with);
}

/// The confined Wasm worker this build made, when the system can run it,
/// and what holds it: `lt-wasm-worker` in the nearest directory above the
/// test binary that holds one, as the target directory does once the
/// workspace is built.
pub(crate) fn confined_worker() -> Option<(PathBuf, WorkerBound)> {
    let test = std::env::current_exe().ok()?;
    let Some(helper) = test
        .ancestors()
        .map(|directory| directory.join("lt-wasm-worker"))
        .find(|helper| helper.is_file())
    else {
        println!("No confined Wasm worker to measure — lt-wasm-worker is not built");
        return None;
    };
    match Loader::probe_wasm_worker(&helper) {
        Ok(bound) => Some((helper, bound)),
        Err(reason) => {
            println!("No confined Wasm worker to measure — {reason}");
            None
        }
    }
}

/// Whether ABBA round `round` runs with the plugin: rounds 0, 3, 4, 7…
/// run without it and 1, 2, 5, 6… with it.
fn with_plugin(round: usize) -> bool {
    matches!(round % 4, 1 | 2)
}

/// Probe rounds on `threads` threads at once, `rounds` each.
fn concurrent_rounds(
    shared: Option<&SharedProvider>,
    threads: usize,
    rounds: usize,
    head: &[u8],
) -> Vec<Duration> {
    let start = Barrier::new(threads);
    let providers = StillProviders::builtin(false);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    (0..rounds)
                        .map(|_| probe_round(&providers, shared, head))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().unwrap())
            .collect()
    })
}

/// The `percent` percentile of sorted `times`, by nearest rank.
fn percentile(times: &[Duration], percent: usize) -> Duration {
    let rank = (times.len() * percent).div_ceil(100).max(1);
    times[rank - 1]
}

/// Prints the median, 95th percentile and maximum of `times`, and returns
/// the first two.
fn report(name: &str, mut times: Vec<Duration>) -> (Duration, Duration) {
    times.sort_unstable();
    let p50 = percentile(&times, 50);
    let p95 = percentile(&times, 95);
    println!(
        "{name:<34} n={:<5} p50={:>10.3?} p95={:>10.3?} max={:>10.3?}",
        times.len(),
        p50,
        p95,
        times.last().unwrap()
    );
    (p50, p95)
}

/// Prints what the plugin adds to the median and 95th percentile.
fn added(without: (Duration, Duration), with: (Duration, Duration)) {
    let signed = |with: Duration, without: Duration| {
        if with >= without {
            format!("+{:.3?}", with - without)
        } else {
            format!("-{:.3?}", without - with)
        }
    };
    println!(
        "{:<34}         p50={:>10} p95={:>10}",
        "  plugin adds",
        signed(with.0, without.0),
        signed(with.1, without.1)
    );
}

/// Runs every measurement and prints the summaries: the reader `rounds`
/// times each way over `pages` pages, and `probe_rounds_each` probe rounds
/// each way.
fn measure(pages: u8, rounds: usize, probe_rounds_each: usize) {
    let home = starter_profile();
    let plugin = home.started();
    assert!(
        plugin.fingerprint().starts_with("org.example.netpbm@"),
        "the starter plugin runs"
    );
    let directory = tempfile::tempdir().unwrap();
    let book = jpeg_book(directory.path(), pages);
    let mut head = jpeg_page(0);
    assert!(head.len() >= MAX_PROBE_HEAD, "a page fills a probe head");
    head.truncate(MAX_PROBE_HEAD);

    let mut open = [Vec::new(), Vec::new()];
    let mut turn = [Vec::new(), Vec::new()];
    for round in 0..rounds * 2 {
        let with = with_plugin(round);
        let launch = if with {
            let launch = home.launch().with_plugins();
            assert!(
                launch
                    .still_providers()
                    .plugins
                    .fingerprint()
                    .starts_with("org.example.netpbm@"),
                "the reader's registries get the plugin"
            );
            launch
        } else {
            home.launch()
        };
        let reading = read(&book, launch, usize::from(pages) - 1);
        open[usize::from(with)].push(reading.open);
        turn[usize::from(with)].extend(reading.turns);
    }
    println!("Reader, {pages} JPEG pages of 1200x1800:");
    for (name, [without, with]) in [("open", open), ("turn", turn)] {
        let split =
            |times: Vec<(Duration, Duration)>| -> (Vec<_>, Vec<_>) { times.into_iter().unzip() };
        let ((without_readable, without_full), (with_readable, with_full)) =
            (split(without), split(with));
        for (what, without, with) in [
            ("readable", without_readable, with_readable),
            ("full", without_full, with_full),
        ] {
            let without = report(&format!("{name} {what}, built-ins"), without);
            let with = report(&format!("{name} {what}, + starter plugin"), with);
            added(without, with);
        }
    }

    let in_process = StillProviders {
        svg: false,
        plugins: plugin,
    };
    assert_eq!(isolation(&in_process.plugins), [Isolation::InProcess]);
    println!("Probe round, {} byte JPEG head:", head.len());
    probe_rounds(
        "starter plugin, in process",
        &in_process,
        &head,
        probe_rounds_each,
    );
    if let Some((helper, _)) = confined_worker() {
        let confined = StillProviders {
            svg: false,
            plugins: home.started_beside(&helper.with_file_name("lt-app")),
        };
        assert_eq!(isolation(&confined.plugins), [Isolation::Worker]);
        probe_rounds(
            "starter plugin, confined worker",
            &confined,
            &head,
            probe_rounds_each,
        );
    }

    // A slow plugin's probe is in every round, and the threads wait their
    // turn for it.
    let threads = Limits::default().workers;
    let slow = slow_plugin();
    println!("Probe rounds on {threads} threads, one shared plugin taking {SLOW_PROBE:?}:");
    let alone = report(
        "built-ins",
        concurrent_rounds(None, threads, probe_rounds_each, &head),
    );
    let slowed = report(
        "+ slow plugin",
        concurrent_rounds(Some(&slow), threads, probe_rounds_each, &head),
    );
    added(alone, slowed);
    let (single, _) = report(
        "+ slow plugin, one thread",
        concurrent_rounds(Some(&slow), 1, probe_rounds_each, &head),
    );
    assert!(single >= SLOW_PROBE && slowed.1 >= SLOW_PROBE);
}

#[test]
fn plugin_cost_harness_runs_cleanly_at_ci_scale() {
    measure(2, 1, 4);
}

#[test]
#[ignore = "run with --release --run-ignored only --no-capture"]
fn plugin_cost_on_page_open() {
    measure(24, 5, 2_000);
}
