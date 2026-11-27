//! Every checked-in seed, and a fixed walk of mutations from each, through
//! its harness on stable Rust: no panic, no input over the time bound, and no
//! input that holds more heap, or asks for a larger block, than the bound
//! below, which sits well inside libFuzzer's default 2 GiB memory limit.
//! An input still running at the time bound is saved and the run aborted, so
//! a hang fails the lane instead of stalling it.
//!
//! The heap bound counts what Rust code allocates. libheif's C and C++ heap
//! and the memory-mapped rings and arenas are outside it; on Linux the whole
//! run's peak resident set, held to libFuzzer's limit, bounds them.
//!
//! This is the corpus check every CI lane runs without nightly or
//! sanitizers. The mutations come from a seeded generator, so a failure
//! names its seed and step and reproduces the same way everywhere; the
//! failing input is also written under the test's scratch directory, ready
//! for `cargo fuzz run <target> <file>`.
//!
//! The test binary holds this one test, so the counting allocator sees only
//! the harness work it measures.

use std::alloc::{GlobalAlloc, Layout, System};
use std::any::Any;
use std::io::Write;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use lt_fuzz::{TARGETS, Target, Verdict};

/// The system allocator, counting the bytes live and the largest request.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static LARGEST: AtomicUsize = AtomicUsize::new(0);

/// Counts a request before the system answers it, so a refused one counts
/// too, as libFuzzer's malloc limit does.
fn asked(size: usize) {
    LARGEST.fetch_max(size, Ordering::Relaxed);
}

fn grew(size: usize) {
    let live = LIVE.fetch_add(size, Ordering::Relaxed) + size;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

// SAFETY: every call forwards to `System` with the caller's arguments; the
// counters only observe the sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        asked(layout.size());
        // SAFETY: the caller upholds `alloc`'s contract.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            grew(layout.size());
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        asked(layout.size());
        // SAFETY: the caller upholds `alloc_zeroed`'s contract.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            grew(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `dealloc`'s contract.
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        asked(new_size);
        // SAFETY: the caller upholds `realloc`'s contract.
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
            grew(new_size);
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Heap one input may hold at once, and the largest block it may request: a
/// quarter of libFuzzer's default `-rss_limit_mb`, which also caps one
/// `malloc`.
const HEAP_BYTES: usize = 512 << 20;
/// Time one input may take in an unoptimised, coverage-instrumented build on
/// the slowest CI lane. The slowest input takes about 70 ms in an
/// unoptimised build on a desktop machine.
const TIME: Duration = Duration::from_secs(10);
/// Mutants made from each seed.
const MUTANTS: u64 = 64;
/// Peak resident set of the whole run: libFuzzer's default `-rss_limit_mb`.
#[cfg(target_os = "linux")]
const RSS_BYTES: u64 = 2 << 30;

/// SplitMix64: the same sequence from a seed on every platform.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A value below `bound`, which must be positive.
    fn below(&mut self, bound: usize) -> usize {
        let bound = u64::try_from(bound).expect("usize fits u64");
        usize::try_from(self.next() % bound).expect("below a usize bound")
    }

    fn byte(&mut self) -> u8 {
        self.next().to_le_bytes()[0]
    }
}

/// FNV-1a, so each seed's walk depends on its path and nothing else.
fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xCBF2_9CE4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3)
    })
}

/// Values that sit on the edges sizes and counts are checked against.
const EDGES: [u32; 10] = [
    0,
    1,
    0x7F,
    0x80,
    0xFF,
    0xFFFF,
    0x7FFF_FFFF,
    0x8000_0000,
    0xFFFF_FFFE,
    u32::MAX,
];

/// One to four of libFuzzer's simple mutations; `donor` is another seed of
/// the same target to splice from.
fn mutate(rng: &mut Rng, input: &mut Vec<u8>, donor: &[u8]) {
    for _ in 0..=rng.below(4) {
        let len = input.len();
        match rng.below(8) {
            0 if len > 0 => {
                let at = rng.below(len);
                input[at] ^= 1 << rng.below(8);
            }
            1 if len > 0 => {
                let at = rng.below(len);
                input[at] = EDGES[rng.below(5)].to_le_bytes()[0];
            }
            2 if len >= 4 => {
                let at = rng.below(len - 3);
                let edge = EDGES[rng.below(EDGES.len())];
                let bytes = if rng.next() & 1 == 0 {
                    edge.to_le_bytes()
                } else {
                    edge.to_be_bytes()
                };
                input[at..at + 4].copy_from_slice(&bytes);
            }
            3 => {
                let at = rng.below(len + 1);
                input.insert(at, rng.byte());
            }
            4 if len > 0 => {
                input.remove(rng.below(len));
            }
            5 if len > 0 => input.truncate(rng.below(len)),
            6 if len > 0 => {
                let start = rng.below(len);
                let end = len.min(start + 1 + rng.below(64));
                let chunk = input[start..end].to_vec();
                let at = rng.below(len + 1);
                input.splice(at..at, chunk);
            }
            _ if !donor.is_empty() => {
                let start = rng.below(donor.len());
                let end = donor.len().min(start + 1 + rng.below(256));
                let at = rng.below(len + 1);
                input.splice(at..at, donor[start..end].iter().copied());
            }
            _ => input.push(rng.byte()),
        }
    }
}

/// What one input cost.
struct Cost {
    verdict: Result<Verdict, String>,
    time: Duration,
    /// Heap held above what was live before the input.
    heap: usize,
    /// The largest single request.
    largest: usize,
}

/// The message and location of the last panic, from the hook.
static PANIC: Mutex<Option<String>> = Mutex::new(None);

/// The input under test, for the watchdog.
struct Running {
    target: &'static str,
    label: String,
    input: Vec<u8>,
    start: Instant,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

/// Saves the input under test and aborts the run once that input has run
/// past [`TIME`]. An input that never returns would otherwise hang the lane.
fn watch(failures: PathBuf) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(running) = running.as_ref()
                && running.start.elapsed() > TIME
            {
                let saved = save(&failures, running.target, &running.label, &running.input);
                // Straight to the process's stderr: the test harness captures
                // `eprintln!`, and the capture dies with the abort. The abort
                // follows whether or not the write succeeds.
                let _ = writeln!(
                    std::io::stderr(),
                    "{}/{} ({}) ran past {TIME:?}",
                    running.target,
                    running.label,
                    saved.display()
                );
                std::process::abort();
            }
        }
    });
}

fn run(target: &Target, input: &[u8]) -> Cost {
    let base = LIVE.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    LARGEST.store(0, Ordering::Relaxed);
    let start = Instant::now();
    let verdict = panic::catch_unwind(AssertUnwindSafe(|| (target.run)(input))).map_err(
        |payload: Box<dyn Any + Send>| {
            let recorded = PANIC
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            recorded.unwrap_or_else(|| {
                payload
                    .downcast_ref::<&str>()
                    .map(ToString::to_string)
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "a panic without a message".into())
            })
        },
    );
    Cost {
        verdict,
        time: start.elapsed(),
        heap: PEAK.load(Ordering::Relaxed).saturating_sub(base),
        largest: LARGEST.load(Ordering::Relaxed),
    }
}

/// The seeds of `target`, in name order.
fn seeds(corpus: &Path, target: &str) -> Vec<(String, Vec<u8>)> {
    let mut seeds: Vec<_> = std::fs::read_dir(corpus.join(target))
        .unwrap_or_else(|error| panic!("{target} has no corpus: {error}"))
        .map(|entry| {
            let entry = entry.expect("a readable corpus");
            let name = entry.file_name().into_string().expect("UTF-8 seed names");
            (name, std::fs::read(entry.path()).expect("a readable seed"))
        })
        .collect();
    seeds.sort();
    seeds
}

/// The slowest and hungriest input of a target.
#[derive(Default)]
struct Worst {
    time: (Duration, String),
    heap: (usize, String),
}

#[cfg(target_os = "linux")]
fn peak_rss() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    let kib: u64 = line
        .trim_start_matches("VmHWM:")
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .ok()?;
    Some(kib << 10)
}

fn save(failures: &Path, target: &str, name: &str, input: &[u8]) -> PathBuf {
    let directory = failures.join(target);
    std::fs::create_dir_all(&directory).expect("a writable scratch directory");
    let path = directory.join(name);
    std::fs::write(&path, input).expect("a writable scratch directory");
    path
}

#[test]
fn seeds_and_their_mutants_stay_within_bounds() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../corpus");
    let failures = Path::new(env!("CARGO_TARGET_TMPDIR")).join("fuzz-failures");
    let default_hook = panic::take_hook();
    panic::set_hook(Box::new(|info| {
        *PANIC
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(info.to_string());
    }));
    watch(failures.clone());
    let mut problems = Vec::new();
    let mut report = Vec::new();
    for target in &TARGETS {
        let seeds = seeds(&corpus, target.name);
        let mut worst = Worst::default();
        let mut runs = 0;
        for (index, (name, bytes)) in seeds.iter().enumerate() {
            let donor = &seeds[(index + 1) % seeds.len()].1;
            let mut rng = Rng(fnv(&format!("{}/{name}", target.name)));
            for step in 0..=MUTANTS {
                let mut input = bytes.clone();
                if step > 0 {
                    mutate(&mut rng, &mut input, donor);
                }
                let label = if step == 0 {
                    name.clone()
                } else {
                    format!("{name}-mutant-{step}")
                };
                *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = Some(Running {
                    target: target.name,
                    label: label.clone(),
                    input: input.clone(),
                    start: Instant::now(),
                });
                let cost = run(target, &input);
                *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = None;
                runs += 1;
                let mut wrong = Vec::new();
                if let Err(message) = &cost.verdict {
                    wrong.push(format!("panicked: {message}"));
                }
                if cost.time > TIME {
                    wrong.push(format!("took {:?}", cost.time));
                }
                if cost.heap > HEAP_BYTES || cost.largest > HEAP_BYTES {
                    wrong.push(format!(
                        "held {} MiB, largest block {} MiB",
                        cost.heap >> 20,
                        cost.largest >> 20
                    ));
                }
                if !wrong.is_empty() {
                    let saved = save(&failures, target.name, &label, &input);
                    problems.push(format!(
                        "{}/{label} ({}): {}",
                        target.name,
                        saved.display(),
                        wrong.join("; ")
                    ));
                }
                if cost.time > worst.time.0 {
                    worst.time = (cost.time, label.clone());
                }
                if cost.heap > worst.heap.0 {
                    worst.heap = (cost.heap, label);
                }
            }
        }
        report.push(format!(
            "{:<17} {:>3} seeds {:>5} runs  slowest {:>9.1?} {}  most heap {:>5} KiB {}",
            target.name,
            seeds.len(),
            runs,
            worst.time.0,
            worst.time.1,
            worst.heap.0 >> 10,
            worst.heap.1
        ));
    }
    panic::set_hook(default_hook);
    println!("{}", report.join("\n"));
    #[cfg(target_os = "linux")]
    if let Some(rss) = peak_rss() {
        println!("peak resident set {} MiB", rss >> 20);
        assert!(
            rss <= RSS_BYTES,
            "the replay's resident set peaked at {} MiB",
            rss >> 20
        );
    }
    assert!(
        problems.is_empty(),
        "inputs broke their bounds:\n{}",
        problems.join("\n")
    );
}
