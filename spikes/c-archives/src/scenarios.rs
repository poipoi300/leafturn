//! The measurements: each scenario opens a fixture through a backend and
//! returns one JSON object. Run each in its own process so that memory
//! figures are not polluted by an earlier scenario.

use crate::backend::{Backend, BackendError, EntryRow, Opened, Sink};
use crate::fixtures::catalog::Store;
use crate::fixtures::content::SplitMix64;
use crate::fixtures::names::{
    self, JAPANESE, case_body, duplicate_cases, mixed_cases, shift_jis_cases, utf8_cases,
};
use crate::metrics::{cpu_seconds, memory, percentile, reset_peak};
use crate::probe::{Probe, progress_gaps};
use crate::registry;
use lt_core::natural::compare_entry_paths;
use lt_provider_zip::{
    DEFAULT_INDEX_BUDGET, EntryIter, NamePolicy, ZipIndex, decode_name, locate_directory,
};
use lt_source::{ByteSource, CancelToken, FileSource, Window};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, String>;

/// A fixture opened through a probe, and the same probe as a plain source.
type Probed = (Arc<Probe<FileSource>>, Arc<dyn ByteSource>);

/// Output beyond this many bytes ends a damaged-archive run as a suspected bomb.
const BOMB_CAP: u64 = 256 << 20;

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn open_source(path: &Path, token: &CancelToken) -> Result<Probed> {
    let file = FileSource::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let probe = Arc::new(Probe::new(file, token.clone()));
    let source: Arc<dyn ByteSource> = probe.clone();
    Ok((probe, source))
}

/// Starts a fresh peak-memory window; a failure would leave every "peak growth" figure meaningless.
fn start_peak() -> Result<()> {
    reset_peak().map_err(|error| format!("cannot reset peak memory: {error}"))
}

fn cpu() -> Result<f64> {
    cpu_seconds().map_err(|error| format!("cannot read CPU time: {error}"))
}

fn backend_named(id: &str) -> Result<Box<dyn Backend>> {
    registry::backend(id).ok_or_else(|| {
        format!(
            "unknown or disabled backend {id}; available: {:?}",
            registry::ids()
        )
    })
}

fn error_json(error: &BackendError) -> Value {
    json!({"category": error.category(), "message": error.message()})
}

/// Counts what a sink is given and timestamps progress.
struct Measure {
    token: CancelToken,
    honour_cancel: bool,
    started: Instant,
    out_bytes: u64,
    discarded_bytes: u64,
    per_member: Vec<(u32, u64)>,
    event_micros: Vec<u64>,
    cap: Option<u64>,
    capped: bool,
}

impl Measure {
    fn new(token: &CancelToken) -> Self {
        Self {
            token: token.clone(),
            honour_cancel: true,
            started: Instant::now(),
            out_bytes: 0,
            discarded_bytes: 0,
            per_member: Vec::new(),
            event_micros: Vec::new(),
            cap: None,
            capped: false,
        }
    }

    fn note(&mut self) {
        let micros = u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let due = self
            .event_micros
            .last()
            .is_none_or(|&last| micros.saturating_sub(last) >= 1000);
        if due {
            self.event_micros.push(micros);
        }
        if self
            .cap
            .is_some_and(|cap| self.out_bytes + self.discarded_bytes >= cap)
        {
            self.capped = true;
        }
    }
}

impl Sink for Measure {
    fn cancelled(&self) -> bool {
        self.capped || (self.honour_cancel && self.token.is_cancelled())
    }

    fn data(&mut self, ordinal: u32, chunk: &[u8]) {
        self.out_bytes += chunk.len() as u64;
        match self.per_member.last_mut() {
            Some((last, total)) if *last == ordinal => *total += chunk.len() as u64,
            _ => self.per_member.push((ordinal, chunk.len() as u64)),
        }
        self.note();
    }

    fn discarded(&mut self, _ordinal: u32, bytes: u64) {
        self.discarded_bytes += bytes;
        self.note();
    }
}

/// What one extraction cost.
struct Run {
    wall_ms: f64,
    cpu_s: f64,
    peak_rss_kib: u64,
    source_bytes: u64,
    source_calls: u64,
    out_bytes: u64,
    discarded_bytes: u64,
    first_progress_ms: Option<f64>,
    max_progress_gap_ms: Option<f64>,
    result: std::result::Result<(), BackendError>,
}

impl Run {
    fn to_json(&self) -> Value {
        json!({
            "wall_ms": self.wall_ms,
            "cpu_s": self.cpu_s,
            "peak_rss_kib": self.peak_rss_kib,
            "source_bytes": self.source_bytes,
            "source_calls": self.source_calls,
            "out_bytes": self.out_bytes,
            "discarded_bytes": self.discarded_bytes,
            "first_progress_ms": self.first_progress_ms,
            "max_progress_gap_ms": self.max_progress_gap_ms,
            "error": self.result.as_ref().err().map(error_json),
        })
    }
}

fn timed_extract(
    opened: &mut dyn Opened,
    probe: &Probe<FileSource>,
    token: &CancelToken,
    wanted: &[u32],
) -> Result<(Run, Measure)> {
    let mut sink = Measure::new(token);
    start_peak()?;
    let cpu_before = cpu()?;
    probe.restart();
    sink.started = Instant::now();
    let result = opened.extract(wanted, &mut sink);
    let elapsed = sink.started.elapsed();
    let cpu = cpu()? - cpu_before;
    let traffic = probe.traffic();
    let end = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
    let mut events: Vec<u64> = probe.events().iter().map(|event| event.micros).collect();
    events.extend(&sink.event_micros);
    events.sort_unstable();
    let (first, gap) = progress_gaps(&events, end);
    let run = Run {
        wall_ms: millis(elapsed),
        cpu_s: cpu,
        peak_rss_kib: memory()
            .map_err(|error| format!("cannot read memory: {error}"))?
            .peak_rss_kib,
        source_bytes: traffic.bytes,
        source_calls: traffic.calls,
        out_bytes: sink.out_bytes,
        discarded_bytes: sink.discarded_bytes,
        first_progress_ms: first,
        max_progress_gap_ms: gap,
        result,
    };
    Ok((run, sink))
}

/// A second instance of the archive that supplies entry facts (sizes, names).
///
/// Some adapters read from the source when asked for an entry, which would
/// leave that read out of the instance being measured and make a lazily
/// cached header look free.
fn unmeasured_listing(backend: &dyn Backend, fixture: &Path) -> Result<Box<dyn Opened>> {
    let file =
        FileSource::open(fixture).map_err(|error| format!("{}: {error}", fixture.display()))?;
    backend
        .open(Arc::new(file))
        .map_err(|error| error.to_string())
}

/// Keeps the bytes of one member, to compare them with what was written.
#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
}

impl Sink for Capture {
    fn cancelled(&self) -> bool {
        false
    }

    fn data(&mut self, _ordinal: u32, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
    }

    fn discarded(&mut self, _ordinal: u32, _bytes: u64) {}
}

/// Non-directory ordinals in archive order.
fn member_ordinals(opened: &mut dyn Opened) -> Vec<u32> {
    (0..crate::ordinal(opened.len()))
        .filter(|&ordinal| opened.entry(ordinal).is_some_and(|row| !row.is_dir))
        .collect()
}

/// Opens `fixture` and reports index time, memory and traffic.
fn index(backend: &str, fixture: &Path) -> Result<Value> {
    let backend = backend_named(backend)?;
    let token = CancelToken::new();
    let (probe, source) = open_source(fixture, &token)?;
    let file_bytes = source
        .len()
        .ok_or_else(|| format!("{} has no known length", fixture.display()))?;
    start_peak()?;
    let before = memory().map_err(|error| error.to_string())?;
    let cpu_before = cpu()?;
    probe.restart();
    let started = Instant::now();
    let opened = backend.open(source);
    let elapsed = started.elapsed();
    let cpu_used = cpu()? - cpu_before;
    let after = memory().map_err(|error| error.to_string())?;
    let traffic = probe.traffic();
    let base = json!({
        "file_bytes": file_bytes,
        "open_ms": millis(elapsed),
        "cpu_s": cpu_used,
        "bytes_read": traffic.bytes,
        "read_calls": traffic.calls,
        "rss_before_kib": before.rss_kib,
        "rss_after_kib": after.rss_kib,
        "rss_growth_kib": after.rss_kib.saturating_sub(before.rss_kib),
        "peak_growth_kib": after.peak_rss_kib.saturating_sub(before.rss_kib),
    });
    let mut out = base;
    match opened {
        Ok(opened) => {
            let info = opened.info();
            out["entries"] = json!(opened.len());
            out["format"] = json!(info.format);
            out["solid"] = json!(info.solid);
            out["blocks"] = json!(info.blocks);
            out["resident_hint_bytes"] = json!(info.resident_hint);
        }
        Err(error) => out["error"] = error_json(&error),
    }
    Ok(out)
}

/// Streams the first `rows` entries of a ZIP with the bounded iterator.
fn first_rows(fixture: &Path, rows: u64) -> Result<Value> {
    let token = CancelToken::new();
    let (probe, source) = open_source(fixture, &token)?;
    start_peak()?;
    let before = memory().map_err(|error| error.to_string())?;
    probe.restart();
    let started = Instant::now();
    let location = locate_directory(&*source).map_err(|error| error.to_string())?;
    let mut iter = EntryIter::new(&*source, location).map_err(|error| error.to_string())?;
    let mut seen = 0_u64;
    while seen < rows
        && iter
            .next_entry()
            .map_err(|error| error.to_string())?
            .is_some()
    {
        seen += 1;
    }
    let elapsed = started.elapsed();
    let after = memory().map_err(|error| error.to_string())?;
    Ok(json!({
        "announced_entries": location.entry_count,
        "rows_read": seen,
        "first_rows_ms": millis(elapsed),
        "bytes_read": probe.traffic().bytes,
        "read_calls": probe.traffic().calls,
        "rss_growth_kib": after.rss_kib.saturating_sub(before.rss_kib),
        "peak_growth_kib": after.peak_rss_kib.saturating_sub(before.rss_kib),
    }))
}

/// Latency and bytes read for random members of an opened archive.
fn random_member(backend: &str, fixture: &Path, count: usize) -> Result<Value> {
    let backend = backend_named(backend)?;
    let token = CancelToken::new();
    let (probe, source) = open_source(fixture, &token)?;
    let mut opened = backend.open(source).map_err(|error| error.to_string())?;
    let mut facts = unmeasured_listing(backend.as_ref(), fixture)?;
    let total = u32::try_from(opened.len()).map_err(|_| "too many entries".to_owned())?;
    let mut rng = SplitMix64::new(0xA11CE);
    let mut latencies = Vec::new();
    let mut overheads = Vec::new();
    let mut verified = 0_usize;
    let mut skipped_directories = 0_usize;
    while latencies.len() < count {
        let ordinal =
            u32::try_from(rng.next_u64() % u64::from(total)).map_err(|error| error.to_string())?;
        let Some(row) = facts.entry(ordinal) else {
            return Err(format!("no entry {ordinal}"));
        };
        if row.is_dir {
            skipped_directories += 1;
            continue;
        }
        let (run, sink) = timed_extract(opened.as_mut(), &probe, &token, &[ordinal])?;
        run.result.map_err(|error| error.to_string())?;
        latencies.push(run.wall_ms);
        overheads.push(run.source_bytes as f64);
        if sink.out_bytes == row.size {
            verified += 1;
        }
    }
    Ok(json!({
        "entries": total,
        "samples": latencies.len(),
        "size_verified": verified,
        "skipped_directories": skipped_directories,
        "latency_ms_p50": percentile(&latencies, 0.5),
        "latency_ms_p95": percentile(&latencies, 0.95),
        "latency_ms_p99": percentile(&latencies, 0.99),
        "latency_ms_max": percentile(&latencies, 1.0),
        "source_bytes_mean": overheads.iter().sum::<f64>() / overheads.len().max(1) as f64,
        "source_bytes_max": percentile(&overheads, 1.0),
    }))
}

/// Ten nearby members against the farthest alone, on a solid archive.
fn solid(backend: &str, fixture: &Path, depth_permille: usize, naive: bool) -> Result<Value> {
    let backend = backend_named(backend)?;
    let token = CancelToken::new();
    let (probe, source) = open_source(fixture, &token)?;
    let mut opened = backend.open(source).map_err(|error| error.to_string())?;
    let members = member_ordinals(opened.as_mut());
    if members.len() < 10 {
        return Err(format!("only {} members", members.len()));
    }
    let far_index = ((members.len() - 1) * depth_permille / 1000).max(9);
    let far = members[far_index];
    let ten: Vec<u32> = members[far_index - 9..=far_index].to_vec();
    let expected_far = opened
        .entry(far)
        .map(|row| row.size)
        .ok_or_else(|| format!("no entry {far}"))?;
    let expected_ten = ten
        .iter()
        .map(|&o| {
            opened
                .entry(o)
                .map(|row| row.size)
                .ok_or_else(|| format!("no entry {o}"))
        })
        .sum::<Result<u64>>()?;
    let (alone, _) = timed_extract(opened.as_mut(), &probe, &token, &[far])?;
    let (batch, _) = timed_extract(opened.as_mut(), &probe, &token, &ten)?;
    let (again, _) = timed_extract(opened.as_mut(), &probe, &token, &[far])?;
    let mut out = json!({
        "members": members.len(),
        "depth_permille": depth_permille,
        "far_ordinal": far,
        "far_rank": far_index,
        "expected_far_bytes": expected_far,
        "expected_ten_bytes": expected_ten,
        "alone": alone.to_json(),
        "ten_one_pass": batch.to_json(),
        "alone_again": again.to_json(),
        "ratio_ten_over_alone": batch.wall_ms / alone.wall_ms.min(again.wall_ms),
        "ratio_ten_over_first_alone": batch.wall_ms / alone.wall_ms,
        // "correct" is a length check against the listing: the run ended without
        // error and produced as many bytes as the entry's size. The harness does
        // not compare content here; backends verify their own checksums.
        "alone_correct": alone.out_bytes == expected_far && alone.result.is_ok(),
        "ten_correct": batch.out_bytes == expected_ten && batch.result.is_ok(),
    });
    if naive {
        let mut total = 0.0;
        for &ordinal in &ten {
            let (run, _) = timed_extract(opened.as_mut(), &probe, &token, &[ordinal])?;
            total += run.wall_ms;
        }
        out["ten_independent_ms"] = json!(total);
        out["ratio_independent_over_alone"] = json!(total / alone.wall_ms);
    }
    Ok(out)
}

/// How quickly an extraction stops after `cancel`.
fn cancel(
    backend: &str,
    fixture: &Path,
    depth_permille: usize,
    delay_ms: u64,
    via: &str,
) -> Result<Value> {
    let backend = backend_named(backend)?;
    let token = CancelToken::new();
    let (probe, source) = open_source(fixture, &token)?;
    let honour_sink = match via {
        "both" => true,
        "source" => false,
        other => return Err(format!("cancel mode {other} is neither both nor source")),
    };
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let worker_token = token.clone();
    let worker = std::thread::spawn(move || {
        let mut opened = backend.open(source)?;
        let members = member_ordinals(opened.as_mut());
        let far = members[(members.len() - 1) * depth_permille / 1000];
        let mut sink = Measure::new(&worker_token);
        sink.honour_cancel = honour_sink;
        let _ = started_tx.send(());
        sink.started = Instant::now();
        let result = opened.extract(&[far], &mut sink);
        Ok::<_, BackendError>((result, sink.out_bytes, sink.discarded_bytes, Instant::now()))
    });
    started_rx
        .recv()
        .map_err(|_| "worker ended before extraction started".to_owned())?;
    std::thread::sleep(Duration::from_millis(delay_ms));
    let cancelled_at = Instant::now();
    token.cancel();
    let (result, out_bytes, discarded, returned_at) = worker
        .join()
        .map_err(|_| "worker panicked".to_owned())?
        .map_err(|error| error.to_string())?;
    let outcome = match &result {
        Ok(()) => "finished-before-cancel",
        Err(BackendError::Cancelled) => "cancelled",
        Err(_) => "failed",
    };
    Ok(json!({
        "via": via,
        "delay_ms": delay_ms,
        "outcome": outcome,
        "ack_ms": millis(returned_at.saturating_duration_since(cancelled_at)),
        "out_bytes_before_stop": out_bytes,
        "discarded_before_stop": discarded,
        "source_bytes": probe.traffic().bytes,
        "error": result.err().map(|error| error_json(&error)),
    }))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// What a name fixture should present: the raw bytes stored and the label NeeView shows.
fn expected_names(fixture_id: &str) -> Result<Vec<(Vec<u8>, String)>> {
    let from_cases = |cases: Vec<names::NameCase>| {
        cases
            .into_iter()
            .map(|case| (case.raw, case.label))
            .collect()
    };
    Ok(match fixture_id {
        "names-sjis" => from_cases(shift_jis_cases()),
        "names-utf8" => from_cases(utf8_cases()),
        "names-mixed" => from_cases(mixed_cases()),
        "names-duplicates" => from_cases(duplicate_cases()),
        "names-7z" => JAPANESE
            .iter()
            .map(|(text, _)| (text.as_bytes().to_vec(), (*text).to_owned()))
            .collect(),
        "duplicates-7z" => [
            "page.png",
            "page.png",
            "dir/page.png",
            "Page.PNG",
            "page.png",
            "dir/page.png",
        ]
        .iter()
        .map(|name| (name.as_bytes().to_vec(), (*name).to_owned()))
        .collect(),
        other => return Err(format!("{other} is not a names fixture")),
    })
}

/// Entry order, names and duplicate identity against a names fixture.
fn names_check(backend: &str, fixture_id: &str, fixture: &Path) -> Result<Value> {
    let expected = expected_names(fixture_id)?;
    let is_own_zip = backend == "own-zip";
    let backend = backend_named(backend)?;
    let token = CancelToken::new();
    let (_, source) = open_source(fixture, &token)?;
    let mut opened = backend.open(source).map_err(|error| error.to_string())?;
    let rows: Vec<EntryRow> = (0..crate::ordinal(opened.len()))
        .filter_map(|n| opened.entry(n))
        .collect();
    let mut raw_matches = 0;
    let mut label_matches = 0;
    let mut mismatches = Vec::new();
    for (row, (raw, label)) in rows.iter().zip(&expected) {
        let raw_ok = row.name == *raw;
        let label_ok = row.name == label.as_bytes();
        raw_matches += usize::from(raw_ok);
        label_matches += usize::from(label_ok);
        if !raw_ok && !label_ok && mismatches.len() < 6 {
            mismatches.push(json!({
                "ordinal": row.ordinal,
                "got": String::from_utf8_lossy(&row.name),
                "got_hex": hex(&row.name),
                "want_label": label,
                "want_raw_hex": hex(raw),
            }));
        }
    }
    let ordinals_ascending = rows
        .iter()
        .enumerate()
        .all(|(position, row)| row.ordinal as usize == position);
    let mut bodies_ok = 0;
    let wanted: Vec<u32> = rows
        .iter()
        .filter(|row| !row.is_dir)
        .map(|row| row.ordinal)
        .collect();
    for &ordinal in &wanted {
        let mut capture = Capture::default();
        let extracted = opened.extract(&[ordinal], &mut capture);
        if extracted.is_ok() && capture.bytes == case_body(ordinal as usize) {
            bodies_ok += 1;
        }
    }
    let mut out = json!({
        "expected_entries": expected.len(),
        "entries": rows.len(),
        "ordinals_ascending": ordinals_ascending,
        "raw_bytes_match": raw_matches,
        "label_utf8_match": label_matches,
        "member_bodies_ok": bodies_ok,
        "members_checked": wanted.len(),
        "mismatches": mismatches,
        "format": opened.info().format,
    });
    if is_own_zip
        && fixture_id.starts_with("names-")
        && fixture_id != "names-7z"
        && fixture_id != "names-duplicates"
    {
        let source = FileSource::open(fixture).map_err(|error| error.to_string())?;
        let index =
            ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).map_err(|error| error.to_string())?;
        let encoding = NamePolicy::Auto {
            fallback: encoding_rs::SHIFT_JIS,
        }
        .resolve_index(&index);
        let decoded = index
            .iter()
            .zip(&expected)
            .filter(|(view, (_, label))| {
                decode_name(view.entry.name, view.name_is_utf8(), encoding) == label.as_str()
            })
            .count();
        out["policy_auto_labels_match"] = json!(decoded);
    }
    Ok(out)
}

/// Whether the backend lists a ZIP in directory order, as .NET's `ZipArchive` does.
fn directory_order(backend: &str, fixture: &Path) -> Result<Value> {
    let backend = backend_named(backend)?;
    let token = CancelToken::new();
    let (_, source) = open_source(fixture, &token)?;
    let mut opened = backend.open(source).map_err(|error| error.to_string())?;
    let names: Vec<String> = (0..crate::ordinal(opened.len()))
        .filter_map(|n| opened.entry(n))
        .map(|row| String::from_utf8_lossy(&row.name).into_owned())
        .collect();
    let by_directory: Vec<String> = (0..40_u32)
        .rev()
        .map(crate::fixtures::zipfx::page_name)
        .collect();
    let by_data: Vec<String> = (0..40_u32).map(crate::fixtures::zipfx::page_name).collect();
    Ok(json!({
        "entries": names.len(),
        "follows_directory_order": names == by_directory,
        "follows_data_order": names == by_data,
        "first": names.first(),
        "last": names.last(),
    }))
}

/// A hostile archive: does the backend fail cleanly, quickly and within bounds?
fn damaged(backend: &str, fixture: &Path) -> Result<Value> {
    let backend = backend_named(backend)?;
    let token = CancelToken::new();
    let (probe, source) = open_source(fixture, &token)?;
    start_peak()?;
    let before = memory().map_err(|error| error.to_string())?;
    let started = Instant::now();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        || -> std::result::Result<(u64, usize, bool, usize), BackendError> {
            let mut opened = backend.open(source)?;
            let unreadable = (0..crate::ordinal(opened.len()))
                .filter(|&ordinal| opened.entry(ordinal).is_none())
                .count();
            let members = member_ordinals(opened.as_mut());
            let mut sink = Measure::new(&token);
            sink.cap = Some(BOMB_CAP);
            let mut failed = None;
            for &ordinal in members.iter().take(8) {
                if let Err(error) = opened.extract(&[ordinal], &mut sink) {
                    failed.get_or_insert(error);
                }
            }
            match failed {
                Some(error) if !sink.capped => Err(error),
                _ => Ok((
                    sink.out_bytes + sink.discarded_bytes,
                    opened.len(),
                    sink.capped,
                    unreadable,
                )),
            }
        },
    ));
    let after = memory().map_err(|error| error.to_string())?;
    let (verdict, detail) = match outcome {
        Ok(Ok((bytes, entries, capped, unreadable))) => (
            if unreadable == 0 {
                "opened-and-read"
            } else {
                "partial"
            },
            json!({"out_bytes": bytes, "entries": entries, "output_cap_hit": capped, "unreadable_entries": unreadable}),
        ),
        Ok(Err(error)) => ("error", error_json(&error)),
        Err(_) => ("panic", Value::Null),
    };
    Ok(json!({
        "verdict": verdict,
        "detail": detail,
        "elapsed_ms": millis(started.elapsed()),
        "bytes_read": probe.traffic().bytes,
        "peak_growth_kib": after.peak_rss_kib.saturating_sub(before.rss_kib),
    }))
}

/// Extracts the last `count` members one at a time: the members of a ZIP whose
/// offsets lie beyond 4 GiB, reached without reading what precedes them.
fn tail_members(backend: &str, fixture: &Path, count: usize) -> Result<Value> {
    let backend = backend_named(backend)?;
    let token = CancelToken::new();
    let (probe, source) = open_source(fixture, &token)?;
    let mut opened = backend.open(source).map_err(|error| error.to_string())?;
    let mut facts = unmeasured_listing(backend.as_ref(), fixture)?;
    let members = member_ordinals(facts.as_mut());
    let tail = &members[members.len().saturating_sub(count)..];
    let mut runs = Vec::new();
    for &ordinal in tail {
        let expected = facts
            .entry(ordinal)
            .map(|row| row.size)
            .ok_or_else(|| format!("no entry {ordinal}"))?;
        let (run, _) = timed_extract(opened.as_mut(), &probe, &token, &[ordinal])?;
        runs.push(json!({
            "ordinal": ordinal,
            "expected_bytes": expected,
            // A length check against the listing, as in `solid`.
            "correct": run.result.is_ok() && run.out_bytes == expected,
            "run": run.to_json(),
        }));
    }
    Ok(json!({"entries": opened.len(), "members": runs}))
}

/// Opens a member of a ZIP as an archive: through a window over the outer
/// file (stored members) or through a spool (any member).
fn nested(
    backend: &str,
    outer: &Path,
    member: usize,
    mode: &str,
    depth_permille: usize,
) -> Result<Value> {
    let inner = backend_named(backend)?;
    let token = CancelToken::new();
    let (probe, source) = open_source(outer, &token)?;
    let index = ZipIndex::open(&source, DEFAULT_INDEX_BUDGET).map_err(|error| error.to_string())?;
    let row = index
        .get(member)
        .ok_or_else(|| format!("no member {member}"))?;
    let name = String::from_utf8_lossy(row.entry.name).into_owned();
    let size = row.entry.uncompressed_size;
    probe.restart();
    let started = Instant::now();
    start_peak()?;
    let before = memory().map_err(|error| error.to_string())?;
    let (inner_source, spool): (Arc<dyn ByteSource>, Option<PathBuf>) = match mode {
        "window" => {
            let location = index
                .locate_member(&source, member)
                .map_err(|error| error.to_string())?;
            let window = Window::new(
                source.clone(),
                location.data_offset,
                location.compressed_size,
            )
            .map_err(|error| error.to_string())?;
            (Arc::new(window), None)
        }
        "spool" => {
            let path = crate::fixtures::hostname::join(
                &std::env::temp_dir(),
                &format!("lt-spike-c-spool-{}-{member}", std::process::id()),
            )
            .map_err(|error| error.to_string())?;
            let mut reader = index
                .open_member(&source, member)
                .map_err(|error| error.to_string())?;
            let mut file = std::fs::File::create(&path).map_err(|error| error.to_string())?;
            std::io::copy(&mut reader, &mut file).map_err(|error| error.to_string())?;
            drop(file);
            let spooled = FileSource::open(&path).map_err(|error| error.to_string())?;
            (Arc::new(spooled), Some(path))
        }
        other => return Err(format!("nested mode {other} is neither window nor spool")),
    };
    let prepared_ms = millis(started.elapsed());
    let outer_bytes_prepare = probe.traffic().bytes;
    let mut opened = inner
        .open(inner_source)
        .map_err(|error| error.to_string())?;
    let listed_ms = millis(started.elapsed());
    let members = member_ordinals(opened.as_mut());
    let far = members[(members.len() - 1) * depth_permille / 1000];
    let mut sink = Measure::new(&token);
    opened
        .extract(&[far], &mut sink)
        .map_err(|error| error.to_string())?;
    let total_ms = millis(started.elapsed());
    let after = memory().map_err(|error| error.to_string())?;
    if let Some(path) = spool {
        let _ = std::fs::remove_file(path);
    }
    Ok(json!({
        "member": name,
        "member_stored_bytes": row.entry.compressed_size,
        "member_expanded_bytes": size,
        "mode": mode,
        "inner_entries": opened.len(),
        "inner_format": opened.info().format,
        "far_ordinal": far,
        "prepared_ms": prepared_ms,
        "listed_ms": listed_ms,
        "total_ms": total_ms,
        "outer_bytes_read_to_prepare": outer_bytes_prepare,
        "outer_bytes_read_total": probe.traffic().bytes,
        "far_out_bytes": sink.out_bytes,
        "peak_growth_kib": after.peak_rss_kib.saturating_sub(before.rss_kib),
    }))
}

/// Sorts every entry name of a ZIP with the natural page-name comparer.
fn sort_names(fixture: &Path) -> Result<Value> {
    let token = CancelToken::new();
    let (_, source) = open_source(fixture, &token)?;
    let index = ZipIndex::open(&source, 1 << 30).map_err(|error| error.to_string())?;
    let names: Vec<String> = index
        .iter()
        .map(|view| String::from_utf8_lossy(view.entry.name).into_owned())
        .collect();
    let mut order: Vec<u32> = (0..crate::ordinal(names.len())).collect();
    // Archives are rarely listed in sorted order; sort a seeded shuffle, which
    // is the case a presorted input would hide.
    let mut rng = SplitMix64::new(0x50_27);
    for position in (1..order.len()).rev() {
        let other = usize::try_from(rng.next_u64() % (position as u64 + 1))
            .map_err(|error| error.to_string())?;
        order.swap(position, other);
    }
    start_peak()?;
    let before = memory().map_err(|error| error.to_string())?;
    let started = Instant::now();
    order.sort_by(|&a, &b| {
        compare_entry_paths(&names[a as usize], &names[b as usize]).then(a.cmp(&b))
    });
    let elapsed = started.elapsed();
    let after = memory().map_err(|error| error.to_string())?;
    let distinct: BTreeSet<_> = order.iter().take(1000).collect();
    let sorted = order.windows(2).all(|pair| {
        compare_entry_paths(&names[pair[0] as usize], &names[pair[1] as usize]).is_le()
    });
    Ok(json!({
        "entries": names.len(),
        "input": "seeded shuffle",
        "sorted": sorted,
        "sort_ms": millis(elapsed),
        "peak_growth_kib": after.peak_rss_kib.saturating_sub(before.rss_kib),
        "first_sorted": order.first().map(|&o| names[o as usize].clone()),
        "head_distinct": distinct.len(),
    }))
}

/// Runs the scenario described by `args` against fixtures in `store`.
///
/// Forms: `index <backend> <fixture>`, `first-rows <fixture> <rows>`,
/// `random-member <backend> <fixture> <count>`,
/// `solid <backend> <fixture> <depth‰> [naive]`,
/// `cancel <backend> <fixture> <depth‰> <delay-ms> <both|source>`,
/// `names <backend> <fixture>`, `directory-order <backend>`,
/// `damaged <backend> <file>`, `tail-members <backend> <fixture> <count>`,
/// `nested <backend> <member> <window|spool> <depth‰> [fixture]`,
/// `archive <backend> <relative-path>` (the `damaged` check on any file),
/// `corpus`, `sort <fixture>`.
///
/// # Errors
///
/// A message describing bad arguments or a failed setup. A backend that
/// fails on the archive is part of the result, not an error here.
pub fn run(args: &[String], store: &Store) -> Result<Value> {
    let arg = |position: usize| {
        args.get(position)
            .map(String::as_str)
            .ok_or_else(|| format!("missing argument {position}"))
    };
    let number = |position: usize| -> Result<usize> {
        arg(position)?
            .parse::<usize>()
            .map_err(|error| format!("argument {position}: {error}"))
    };
    let fixture_path = |id: &str| -> Result<PathBuf> {
        let file = crate::fixtures::catalog::file_name(id).unwrap_or(id);
        Ok(store.path(file))
    };
    let scenario = arg(0)?;
    let mut result = match scenario {
        "index" => index(arg(1)?, &fixture_path(arg(2)?)?)?,
        "first-rows" => first_rows(&fixture_path(arg(1)?)?, number(2)? as u64)?,
        "random-member" => random_member(arg(1)?, &fixture_path(arg(2)?)?, number(3)?)?,
        "solid" => solid(
            arg(1)?,
            &fixture_path(arg(2)?)?,
            number(3)?,
            args.get(4).is_some_and(|flag| flag == "naive"),
        )?,
        "cancel" => cancel(
            arg(1)?,
            &fixture_path(arg(2)?)?,
            number(3)?,
            number(4)? as u64,
            arg(5)?,
        )?,
        "names" => names_check(arg(1)?, arg(2)?, &fixture_path(arg(2)?)?)?,
        "directory-order" => directory_order(arg(1)?, &fixture_path("zip-cd-reordered")?)?,
        "damaged" => damaged(arg(1)?, &store.path("damaged").join(arg(2)?))?,
        "tail-members" => tail_members(arg(1)?, &fixture_path(arg(2)?)?, number(3)?)?,
        "nested" => nested(
            arg(1)?,
            &fixture_path(args.get(5).map_or("nested", String::as_str))?,
            number(2)?,
            arg(3)?,
            number(4)?,
        )?,
        "sort" => sort_names(&fixture_path(arg(1)?)?)?,
        "corpus" => crate::corpus::evaluate(crate::corpus::CORPUS)?,
        "archive" => damaged(arg(1)?, &store.path(arg(2)?))?,
        other => return Err(format!("unknown scenario {other}")),
    };
    result["scenario"] = json!(scenario);
    result["args"] = json!(&args[1..]);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::catalog::{Scale, generate};
    use crate::fixtures::manifest::testing::ScratchDir;

    fn tiny_store(ids: &[&str]) -> (ScratchDir, Store) {
        let dir = ScratchDir::new("scenarios");
        let store = Store {
            root: dir.path().to_path_buf(),
        };
        for &id in ids {
            generate(id, &store, Scale::Tiny, None).unwrap();
        }
        (dir, store)
    }

    #[cfg(target_os = "linux")]
    fn go(store: &Store, args: &[&str]) -> Value {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        run(&args, store).unwrap_or_else(|error| panic!("{args:?}: {error}"))
    }

    // Reads /proc for memory and CPU, which only Linux has.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_scenarios_run_end_to_end_at_tiny_scale() {
        let (_dir, store) = tiny_store(&["zip-10k", "zip-1m", "solid-1g", "solid-1g-highratio"]);

        let index = go(&store, &["index", "own-zip", "zip-10k"]);
        assert_eq!(index["entries"], 200);
        assert!(index["bytes_read"].as_u64().unwrap() > 0);
        assert!(index["bytes_read"].as_u64().unwrap() < index["file_bytes"].as_u64().unwrap());
        let refused = go(&store, &["index", "zip-crate", "solid-1g"]);
        assert!(refused["error"]["category"].is_string());

        let rows = go(&store, &["first-rows", "zip-1m", "100"]);
        assert_eq!(rows["rows_read"], 100);
        assert_eq!(rows["announced_entries"], 5000);

        let random = go(&store, &["random-member", "own-zip", "zip-10k", "20"]);
        assert_eq!(random["samples"], 20);
        assert_eq!(random["size_verified"], 20);
        let random_crate = go(&store, &["random-member", "zip-crate", "zip-10k", "20"]);
        assert_eq!(random_crate["size_verified"], 20);

        let solid = go(
            &store,
            &["solid", "sevenz-rust2", "solid-1g", "900", "naive"],
        );
        assert_eq!(solid["alone_correct"], true);
        assert_eq!(solid["ten_correct"], true);
        assert!(solid["ratio_ten_over_alone"].as_f64().unwrap() > 0.0);
        assert!(solid["ratio_independent_over_alone"].as_f64().unwrap() > 0.0);

        let stopped = go(
            &store,
            &[
                "cancel",
                "sevenz-rust2",
                "solid-1g-highratio",
                "900",
                "0",
                "both",
            ],
        );
        assert!(
            ["cancelled", "finished-before-cancel"].contains(&stopped["outcome"].as_str().unwrap())
        );
        let source_only = go(
            &store,
            &["cancel", "sevenz-rust2", "solid-1g", "900", "0", "source"],
        );
        assert!(source_only["ack_ms"].as_f64().unwrap() >= 0.0);
    }

    // Reads /proc for memory and CPU, which only Linux has.
    #[cfg(target_os = "linux")]
    #[test]
    fn names_order_and_damage_scenarios_report_per_backend_findings() {
        let (_dir, store) = tiny_store(&[
            "zip-cd-reordered",
            "names-sjis",
            "names-utf8",
            "names-mixed",
            "names-duplicates",
            "names-7z",
            "duplicates-7z",
            "damaged",
        ]);
        for fixture in [
            "names-sjis",
            "names-utf8",
            "names-mixed",
            "names-duplicates",
        ] {
            let own = go(&store, &["names", "own-zip", fixture]);
            assert_eq!(own["ordinals_ascending"], true, "{fixture}");
            assert_eq!(own["raw_bytes_match"], own["expected_entries"], "{fixture}");
            assert_eq!(own["member_bodies_ok"], own["members_checked"], "{fixture}");
            if fixture != "names-duplicates" {
                assert_eq!(
                    own["policy_auto_labels_match"], own["expected_entries"],
                    "{fixture}"
                );
            }
        }
        let seven = go(&store, &["names", "sevenz-rust2", "names-7z"]);
        assert_eq!(seven["label_utf8_match"], seven["expected_entries"]);
        let seven_dups = go(&store, &["names", "sevenz-rust2", "duplicates-7z"]);
        assert_eq!(seven_dups["entries"], 6);

        for backend in ["own-zip", "zip-crate"] {
            let order = go(&store, &["directory-order", backend]);
            assert_eq!(order["entries"], 40, "{backend}");
        }
        assert_eq!(
            go(&store, &["directory-order", "own-zip"])["follows_directory_order"],
            true
        );

        let damaged_dir = store.path("damaged");
        for entry in std::fs::read_dir(&damaged_dir).unwrap() {
            let file = entry.unwrap().file_name().into_string().unwrap();
            let backend = if file.ends_with(".zip") {
                "own-zip"
            } else {
                "sevenz-rust2"
            };
            let result = go(&store, &["damaged", backend, &file]);
            assert_ne!(result["verdict"], "panic", "{backend} {file}");
        }
    }

    // Reads /proc for memory and CPU, which only Linux has.
    #[cfg(target_os = "linux")]
    #[test]
    fn nested_and_sort_scenarios_measure_window_against_spool() {
        let (_dir, store) = tiny_store(&["nested", "zip-1m"]);
        let window = go(&store, &["nested", "sevenz-rust2", "1", "window", "900"]);
        let spool = go(&store, &["nested", "sevenz-rust2", "1", "spool", "900"]);
        assert_eq!(window["far_out_bytes"], spool["far_out_bytes"]);
        let stored = window["member_stored_bytes"].as_u64().unwrap();
        for run in [&window, &spool] {
            let read = run["outer_bytes_read_total"].as_u64().unwrap();
            assert!(read > 0 && read <= stored + (512 << 10), "{run}");
        }
        let deflated = go(&store, &["nested", "sevenz-rust2", "3", "spool", "500"]);
        assert!(deflated["far_out_bytes"].as_u64().unwrap() > 0);
        if crate::fixtures::sparse::sparse_supported_for_test(&store.root) {
            generate("zip-4gib-offsets", &store, Scale::Tiny, None).unwrap();
            let tail = go(
                &store,
                &["tail-members", "own-zip", "zip-4gib-offsets", "3"],
            );
            assert_eq!(tail["members"].as_array().unwrap().len(), 3);
            assert!(tail["members"][0]["correct"].as_bool().unwrap());
        }
        let sorted = go(&store, &["sort", "zip-1m"]);
        assert_eq!(sorted["entries"], 5000);
        assert_eq!(sorted["sorted"], true);
        assert_eq!(sorted["first_sorted"], "vol_0000/ch_000/page_00000.jpg");
    }

    #[test]
    fn bad_arguments_are_reported_not_panicked() {
        let (_dir, store) = tiny_store(&["solid-1g", "nested"]);
        for args in [
            vec!["nope"],
            vec!["index"],
            vec!["index", "no-such-backend", "zip-10k"],
            vec!["index", "own-zip", "missing-fixture"],
            vec!["solid", "own-zip", "zip-10k", "abc"],
            vec!["cancel", "sevenz-rust2", "solid-1g", "500", "0", "sideways"],
            vec!["names", "own-zip", "zip-10k"],
            vec!["nested", "own-zip", "1", "teleport", "500"],
        ] {
            let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
            assert!(run(&args, &store).is_err(), "{args:?}");
        }
    }
}
