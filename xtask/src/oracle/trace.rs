//! Parse versioned traces and compare command observations in recorded order.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::fixtures::{self, MANIFEST_SCHEMA};
use super::shot::{VisiblePage, decode_png};
use super::{Error, at, sha256};

const TRACE_SCHEMA: &str = "leafturn.oracle.trace/1";
const PINNED_NEEVIEW_COMMIT: &str = "686a43362dc4b3c9f2ea014240dbba2d0e9fbcaa";

/// Observations recovered from pixels, keyed by shot filename.
pub type DecodedShots = BTreeMap<String, Vec<VisiblePage>>;

/// A trace checked against the exact fixture manifest bytes.
#[derive(Debug)]
pub struct Trace(TraceData);

#[derive(Debug, Deserialize)]
struct TraceData {
    schema: String,
    id: String,
    layer: String,
    #[serde(default)]
    reference: Option<Value>,
    #[serde(default)]
    host: Option<Value>,
    fixtures: FixtureReference,
    #[serde(default)]
    capture: Option<Value>,
    initial: Initial,
    #[serde(default)]
    setup_log: Option<Vec<Value>>,
    steps: Vec<Step>,
    #[serde(default, rename = "final")]
    final_state: Option<FinalState>,
    shots: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct FixtureReference {
    manifest_sha256: String,
    #[serde(default)]
    books: Option<Vec<String>>,
}

/// Initial state of the capture.
#[derive(Debug, Deserialize)]
pub struct Initial {
    /// Directory of the initial profile, relative to the trace directory.
    pub dir: String,
    /// SHA-256 digests of the initial profile files at capture time.
    #[serde(default)]
    pub files: Option<BTreeMap<String, String>>,
    /// Setup inputs in the order they were applied.
    pub setup: Vec<Value>,
    /// Prior seed trace ID for paired restart sessions, if any.
    #[serde(default)]
    pub from_trace: Option<String>,
    /// SHA-256 of the seed trace's `trace.json` at capture time, if any.
    #[serde(default)]
    pub from_trace_sha256: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FinalState {
    dir: String,
    #[serde(default)]
    files: Option<BTreeMap<String, String>>,
    #[serde(default)]
    finish: Option<Vec<Value>>,
}

/// A recorded input and its reference observation.
#[derive(Debug, Deserialize)]
struct Step {
    phase: String,
    n: usize,
    input: Value,
    shot: Option<String>,
    #[serde(flatten)]
    observed: ObservedCommand,
}

/// The observation produced after one command or configuration step.
#[derive(Debug, Deserialize, Serialize)]
pub struct ObservedCommand {
    /// Whether the reference accepted the input, if execution returned.
    pub executed: Option<bool>,
    /// Script exception, if execution threw.
    pub error: Option<String>,
    /// Stable view and book settings, with the trace's path placeholders.
    pub observe: Option<Value>,
}

/// The state a feature test observed after applying one trace input.
#[derive(Debug)]
pub struct Observation {
    /// Command result and reader state.
    pub command: ObservedCommand,
    /// Visible pages in physical order, if the step has a view.
    pub visible: Option<Vec<VisiblePage>>,
}

impl Trace {
    /// Parse the capture and check its fixture fingerprint and step numbering.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed or unsupported trace data or a different manifest.
    pub fn parse(trace: &[u8], manifest: &[u8]) -> Result<Self, Error> {
        let trace: TraceData = serde_json::from_slice(trace)?;
        if trace.schema != TRACE_SCHEMA {
            return Err(Error::Trace(format!(
                "unsupported schema {:?}",
                trace.schema
            )));
        }
        check_sha256(
            "fixture manifest",
            &trace.fixtures.manifest_sha256,
            manifest,
        )?;
        let manifest: Value = serde_json::from_slice(manifest)?;
        if manifest["schema"] != MANIFEST_SCHEMA {
            return Err(Error::Trace(format!(
                "unsupported fixture schema {}",
                manifest["schema"]
            )));
        }
        for (index, step) in trace.steps.iter().enumerate() {
            let n = index + 1;
            if step.phase != "steps" || step.n != n {
                return Err(Error::Trace(format!(
                    "expected phase 'steps' and step {n}, got {:?} and {}",
                    step.phase, step.n
                )));
            }
            if let Some(shot) = &step.shot
                && !trace.shots.contains_key(shot)
            {
                return Err(Error::Trace(format!(
                    "step {n} names unlisted shot {shot:?}"
                )));
            }
        }
        Ok(Self(trace))
    }

    /// Capture case ID.
    pub fn id(&self) -> &str {
        &self.0.id
    }

    /// The profile and setup to apply before replaying commands.
    pub fn initial(&self) -> &Initial {
        &self.0.initial
    }

    /// Every shot filename referenced by the trace's recorded steps.
    pub fn step_shots(&self) -> impl Iterator<Item = &str> {
        self.0.steps.iter().filter_map(|step| step.shot.as_deref())
    }

    /// True when the trace carries non-synthetic Windows host and pinned 46.3 binary fingerprints.
    pub fn is_real_capture(&self) -> bool {
        let Some(reference) = self.0.reference.as_ref() else {
            return false;
        };
        let Some(host) = self.0.host.as_ref() else {
            return false;
        };
        let app = reference.get("app").and_then(Value::as_str).unwrap_or("");
        let version = reference
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("");
        let commit = reference
            .get("commit")
            .and_then(Value::as_str)
            .unwrap_or("");
        let os = host.get("os").and_then(Value::as_str).unwrap_or("");
        let pkg = reference.get("package");
        let pkg_file = pkg
            .and_then(|value| value.get("file"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let pkg_rev = pkg
            .and_then(|value| value.get("revision"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let pkg_sha = pkg
            .and_then(|value| value.get("sha256"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let exe_sha = reference
            .get("exe_sha256")
            .and_then(Value::as_str)
            .unwrap_or("");
        app == "NeeView"
            && version == "46.3"
            && commit == PINNED_NEEVIEW_COMMIT
            && os.to_ascii_lowercase().contains("windows")
            && !looks_synthetic(os)
            && !pkg_file.is_empty()
            && !looks_synthetic(pkg_file)
            && !looks_synthetic(pkg_rev)
            && is_nonzero_sha256(pkg_sha)
            && is_nonzero_sha256(exe_sha)
    }

    /// Decode every hashed shot in the trace directory.
    ///
    /// # Errors
    ///
    /// Returns an error on an invalid shot name, unreadable or changed PNG, or failed decode.
    pub fn decode_shots(&self, dir: &Path) -> Result<DecodedShots, Error> {
        self.0
            .shots
            .iter()
            .map(|(name, expected)| {
                if !name.ends_with(".png")
                    || !name
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
                {
                    return Err(Error::Trace(format!("invalid shot filename {name:?}")));
                }
                let path = dir.join("shots").join(name);
                let bytes = fs::read(&path).map_err(at(&path))?;
                check_sha256(name, expected, &bytes)?;
                let pages =
                    decode_png(&bytes).map_err(|error| Error::Shot(format!("{name}: {error}")))?;
                Ok((name.clone(), pages))
            })
            .collect()
    }

    /// Feed the recorded inputs to a feature test, stopping at the first differing field.
    ///
    /// The caller imports the initial profile and applies setup before calling this
    /// method. Its callback drives the reader and produces the settled observation.
    ///
    /// # Errors
    ///
    /// Returns an error on raw captures, missing shot evidence or the first field difference.
    pub fn replay(
        &self,
        decoded: &DecodedShots,
        mut run_step: impl FnMut(&Value) -> Observation,
    ) -> Result<(), Error> {
        if self.0.layer != "command" {
            return Err(Error::Trace(format!(
                "command replay does not support layer {:?}",
                self.0.layer
            )));
        }
        for step in &self.0.steps {
            let expected = step
                .shot
                .as_ref()
                .map(|shot| {
                    decoded.get(shot).ok_or_else(|| {
                        Error::Trace(format!(
                            "step {} has no decoded evidence for {shot:?}",
                            step.n
                        ))
                    })
                })
                .transpose()?;
            let actual = run_step(&step.input);
            let want = serde_json::to_value(&step.observed)?;
            let got = serde_json::to_value(&actual.command)?;
            compare(step.n, "", Some(&want), Some(&got))?;
            // A trace without a shot has no pixel observation to compare.
            if let Some(expected) = expected {
                let want = serde_json::to_value(expected)?;
                let got = serde_json::to_value(actual.visible)?;
                compare(step.n, "visible", Some(&want), Some(&got))?;
            }
        }
        Ok(())
    }
}

fn check_sha256(name: &str, expected: &str, bytes: &[u8]) -> Result<(), Error> {
    let actual = sha256(bytes);
    if actual == expected {
        return Ok(());
    }
    Err(Error::Trace(format!(
        "{name} SHA-256 mismatch: expected {expected}, got {actual}"
    )))
}

fn compare(
    step: usize,
    field: &str,
    want: Option<&Value>,
    got: Option<&Value>,
) -> Result<(), Error> {
    if want == got {
        return Ok(());
    }
    match (want, got) {
        (Some(Value::Object(want)), Some(Value::Object(got))) => {
            // Sort explicitly even if serde_json is built with preserve_order.
            let mut keys: Vec<_> = want.keys().chain(got.keys()).collect();
            keys.sort_unstable();
            keys.dedup();
            for key in keys {
                let path = if field.is_empty() {
                    key.to_owned()
                } else {
                    format!("{field}.{key}")
                };
                compare(step, &path, want.get(key), got.get(key))?;
            }
        }
        (Some(Value::Array(want)), Some(Value::Array(got))) => {
            for i in 0..want.len().max(got.len()) {
                compare(step, &format!("{field}[{i}]"), want.get(i), got.get(i))?;
            }
        }
        _ => {
            let show = |value: Option<&Value>| {
                value.map_or_else(|| "<missing>".to_owned(), Value::to_string)
            };
            return Err(Error::Mismatch {
                step,
                field: field.to_owned(),
                expected: show(want),
                actual: show(got),
            });
        }
    }
    Ok(())
}

pub(crate) fn decode_directory(dir: &Path, manifest_path: &Path) -> Result<usize, Error> {
    let path = dir.join("trace.json");
    let bytes = fs::read(&path).map_err(at(&path))?;
    let manifest = fs::read(manifest_path).map_err(at(manifest_path))?;
    let trace = Trace::parse(&bytes, &manifest)?;
    let decoded = trace.decode_shots(dir)?;
    let mut output = serde_json::to_vec_pretty(&decoded)?;
    output.push(b'\n');
    let path = dir.join("decoded.json");
    fs::write(&path, output).map_err(at(&path))?;
    Ok(decoded.len())
}

/// Compare two command-layer capture directories for repeatability against the same manifest.
///
/// Compares fingerprints, setup, step observations, shot filenames, decoded pixel
/// observations, and normalized `History.json` and `UserSetting.json` inside `initial/`
/// and `final/` (checking their recorded SHA-256 digests when present). Ignores volatile
/// `titles` polling, `History.json` `LastAccessTime`, `WindowPlacement`, raw PNG/backup
/// hashes, and `from_trace_sha256`.
///
/// # Errors
///
/// Returns an error if either directory fails verification, uses a non-command layer,
/// or differs on any deterministic observation.
pub fn compare_run_directories(
    dir_a: &Path,
    dir_b: &Path,
    manifest_path: &Path,
) -> Result<usize, Error> {
    let manifest = fs::read(manifest_path).map_err(at(manifest_path))?;
    let trace_a = load_trace(dir_a, &manifest)?;
    let trace_b = load_trace(dir_b, &manifest)?;
    if trace_a.0.layer != "command" || trace_b.0.layer != "command" {
        return Err(Error::Trace(format!(
            "repeatability comparison requires command-layer traces (got {:?} and {:?})",
            trace_a.0.layer, trace_b.0.layer
        )));
    }
    compare_equal("id", &trace_a.0.id, &trace_b.0.id)?;
    compare_opt_json("reference", &trace_a.0.reference, &trace_b.0.reference)?;
    compare_opt_json("host", &trace_a.0.host, &trace_b.0.host)?;
    compare_opt_json("capture", &trace_a.0.capture, &trace_b.0.capture)?;
    compare_equal(
        "fixtures.books",
        &trace_a.0.fixtures.books,
        &trace_b.0.fixtures.books,
    )?;
    compare_equal(
        "initial.from_trace",
        &trace_a.0.initial.from_trace,
        &trace_b.0.initial.from_trace,
    )?;
    compare_json(
        0,
        "initial.setup",
        &Value::Array(trace_a.0.initial.setup.clone()),
        &Value::Array(trace_b.0.initial.setup.clone()),
    )?;
    compare_opt_vec("setup_log", &trace_a.0.setup_log, &trace_b.0.setup_log)?;

    let final_a = trace_a
        .0
        .final_state
        .as_ref()
        .ok_or_else(|| Error::Trace("first trace is missing `final`".to_owned()))?;
    let final_b = trace_b
        .0
        .final_state
        .as_ref()
        .ok_or_else(|| Error::Trace("second trace is missing `final`".to_owned()))?;
    compare_opt_vec("final.finish", &final_a.finish, &final_b.finish)?;

    let decoded_a = trace_a.decode_shots(dir_a)?;
    let decoded_b = trace_b.decode_shots(dir_b)?;
    if trace_a.0.steps.len() != trace_b.0.steps.len() {
        return Err(Error::Trace(format!(
            "step count differs: {} vs {}",
            trace_a.0.steps.len(),
            trace_b.0.steps.len()
        )));
    }
    for (step_a, step_b) in trace_a.0.steps.iter().zip(&trace_b.0.steps) {
        compare_json(step_a.n, "input", &step_a.input, &step_b.input)?;
        compare_json(
            step_a.n,
            "",
            &serde_json::to_value(&step_a.observed)?,
            &serde_json::to_value(&step_b.observed)?,
        )?;
        if step_a.shot != step_b.shot {
            return Err(Error::Mismatch {
                step: step_a.n,
                field: "shot".to_owned(),
                expected: format!("{:?}", step_a.shot),
                actual: format!("{:?}", step_b.shot),
            });
        }
        if let Some(shot) = &step_a.shot {
            let pages_a = serde_json::to_value(&decoded_a[shot])?;
            let pages_b = serde_json::to_value(&decoded_b[shot])?;
            compare_json(step_a.n, "visible", &pages_a, &pages_b)?;
        }
    }

    fixtures::check_safe_relative(&trace_a.0.initial.dir, "initial.dir")?;
    fixtures::check_safe_relative(&trace_b.0.initial.dir, "initial.dir")?;
    fixtures::check_safe_relative(&final_a.dir, "final.dir")?;
    fixtures::check_safe_relative(&final_b.dir, "final.dir")?;

    compare_profile_dir(
        "initial",
        &dir_a.join(&trace_a.0.initial.dir),
        trace_a.0.initial.files.as_ref(),
        &dir_b.join(&trace_b.0.initial.dir),
        trace_b.0.initial.files.as_ref(),
    )?;
    compare_profile_dir(
        "final",
        &dir_a.join(&final_a.dir),
        final_a.files.as_ref(),
        &dir_b.join(&final_b.dir),
        final_b.files.as_ref(),
    )?;
    Ok(trace_a.0.steps.len())
}

fn load_trace(dir: &Path, manifest: &[u8]) -> Result<Trace, Error> {
    let path = dir.join("trace.json");
    let bytes = fs::read(&path).map_err(at(&path))?;
    Trace::parse(&bytes, manifest)
}

fn looks_synthetic(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("synthetic") || lower.contains("mock")
}

fn is_nonzero_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && value.bytes().any(|byte| byte != b'0')
}

fn compare_equal<T: PartialEq + std::fmt::Debug>(field: &str, a: &T, b: &T) -> Result<(), Error> {
    if a == b {
        Ok(())
    } else {
        Err(Error::Trace(format!(
            "repeatability mismatch at {field}: {a:?} vs {b:?}"
        )))
    }
}

fn compare_opt_json(field: &str, a: &Option<Value>, b: &Option<Value>) -> Result<(), Error> {
    let (Some(a), Some(b)) = (a, b) else {
        return Err(Error::Trace(format!(
            "trace is missing required field `{field}` for repeatability comparison"
        )));
    };
    compare_json(0, field, a, b)
}

fn compare_opt_vec(
    field: &str,
    a: &Option<Vec<Value>>,
    b: &Option<Vec<Value>>,
) -> Result<(), Error> {
    let (Some(a), Some(b)) = (a, b) else {
        return Err(Error::Trace(format!(
            "trace is missing required field `{field}` for repeatability comparison"
        )));
    };
    compare_json(0, field, &Value::Array(a.clone()), &Value::Array(b.clone()))
}

fn compare_json(step: usize, field: &str, a: &Value, b: &Value) -> Result<(), Error> {
    compare(step, field, Some(a), Some(b))
}

fn compare_profile_dir(
    label: &str,
    dir_a: &Path,
    files_a: Option<&BTreeMap<String, String>>,
    dir_b: &Path,
    files_b: Option<&BTreeMap<String, String>>,
) -> Result<(), Error> {
    for (file, required, normalizer) in [
        (
            "UserSetting.json",
            true,
            normalize_user_setting as fn(&mut Value),
        ),
        ("History.json", false, normalize_history as fn(&mut Value)),
    ] {
        let path_a = dir_a.join(file);
        let path_b = dir_b.join(file);
        match (path_a.is_file(), path_b.is_file()) {
            (false, false) if !required => {}
            (false, false) => {
                return Err(Error::Trace(format!(
                    "missing required profile file {label}/{file} in both traces"
                )));
            }
            (true, true) => {
                let bytes_a = fs::read(&path_a).map_err(at(&path_a))?;
                let bytes_b = fs::read(&path_b).map_err(at(&path_b))?;
                if let Some(expected) = files_a.and_then(|map| map.get(file)) {
                    check_sha256(&format!("run 1 {label}/{file}"), expected, &bytes_a)?;
                }
                if let Some(expected) = files_b.and_then(|map| map.get(file)) {
                    check_sha256(&format!("run 2 {label}/{file}"), expected, &bytes_b)?;
                }
                let mut a: Value = serde_json::from_slice(&bytes_a)?;
                let mut b: Value = serde_json::from_slice(&bytes_b)?;
                normalizer(&mut a);
                normalizer(&mut b);
                compare_json(0, &format!("{label}/{file}"), &a, &b)?;
            }
            (has_a, has_b) => {
                return Err(Error::Trace(format!(
                    "repeatability mismatch at {label}/{file}: present={has_a} vs present={has_b}"
                )));
            }
        }
    }
    Ok(())
}

fn normalize_history(doc: &mut Value) {
    if let Some(items) = doc.get_mut("Items").and_then(Value::as_array_mut) {
        for item in items {
            if let Some(obj) = item.as_object_mut() {
                obj.remove("LastAccessTime");
            }
        }
    }
}

fn normalize_user_setting(doc: &mut Value) {
    if let Some(config) = doc.get_mut("Config").and_then(Value::as_object_mut) {
        for section in ["Window", "MainView"] {
            if let Some(obj) = config.get_mut(section).and_then(Value::as_object_mut) {
                obj.remove("WindowPlacement");
            }
        }
    }
}
