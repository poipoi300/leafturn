//! Parse versioned traces and compare command observations in recorded order.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::shot::{VisiblePage, decode_png};
use super::{Error, at, fixtures::MANIFEST_SCHEMA, sha256};

const TRACE_SCHEMA: &str = "leafturn.oracle.trace/1";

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
    fixtures: FixtureReference,
    initial: Initial,
    steps: Vec<Step>,
    shots: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct FixtureReference {
    manifest_sha256: String,
}

/// Initial state of the capture.
#[derive(Debug, Deserialize)]
pub struct Initial {
    /// Directory of the initial profile, relative to the trace directory.
    pub dir: String,
    /// Setup inputs in the order they were applied.
    pub setup: Vec<Value>,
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
