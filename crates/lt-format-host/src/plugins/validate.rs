//! What a plugin author runs before publishing (`xtask plugin validate` and
//! `xtask plugin conformance`): the checks discovery and review apply, the
//! component's world, and the PLAN §6.7 conformance checks on the author's
//! own sample files.

use std::path::Path;
use std::sync::Arc;

use lt_format_api::{DecodeRequest, DecodeTarget, FormatProvider, MAX_PROBE_HEAD, ProviderError};

use super::discovery::{Discovered, RootKind, inspect};
use super::load::{Granted, Loader};
use super::manager::assess;
use super::manifest::PluginKind;
use super::store::Store;
use super::trust::TrustStore;
use crate::conformance::{decode, frame_hash, probe_is_pure};
use crate::source::MemorySource;
use crate::wasm::WasmRuntime;

/// What the validator found in one plugin directory.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidationReport {
    /// The plugin, when its directory reads.
    pub plugin: Option<Discovered>,
    /// Facts the review would show.
    pub notes: Vec<String>,
    /// What does not block the plugin but deserves the author's attention.
    pub warnings: Vec<String>,
    /// What keeps it from being enabled.
    pub errors: Vec<String>,
}

impl ValidationReport {
    /// Whether nothing blocks the plugin.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Checks a plugin directory as discovery and review would, against
/// `trust`, then compiles a Wasm payload and checks its world without
/// running any of it.
#[must_use]
pub fn validate(dir: &Path, trust: &TrustStore, runtime: &WasmRuntime) -> ValidationReport {
    let mut report = ValidationReport {
        plugin: None,
        notes: Vec::new(),
        warnings: Vec::new(),
        errors: Vec::new(),
    };
    let found = match inspect(dir, RootKind::CommandLine) {
        Ok(found) => found,
        Err(error) => {
            report.errors.push(error.to_string());
            return report;
        }
    };
    let manifest = &found.manifest;
    report.notes.push(format!(
        "{} {} ({}, {} plugin, API {}.{})",
        manifest.id,
        manifest.version,
        manifest.name,
        manifest.kind.name(),
        manifest.api.major,
        manifest.api.minor
    ));
    report.notes.push(format!(
        "payload {}: {} bytes, SHA-256 {}",
        manifest.payload, found.payload_bytes, found.hash
    ));
    report.notes.extend(manifest.requested.describe());
    if !manifest.settings.is_empty() {
        report
            .notes
            .push(format!("settings: {}", manifest.settings.specs().len()));
    }
    let assessment = assess(&found, trust, &Loader::runnable_kinds());
    report
        .errors
        .extend(assessment.problems.iter().map(super::Problem::describe));
    match (&assessment.signer, assessment.foreign_signature, assessment.trust) {
        (Some(signer), _, _) => report.notes.push(format!("signed by {signer}")),
        (None, true, _) => report.notes.push(
            "signed by a key the given trust store does not hold; Leafturn shows it unsigned until the user pins that key"
                .into(),
        ),
        (None, false, level) => report.notes.push(format!(
            "unsigned: Leafturn lists it as {} and keeps a banner up while it runs",
            level.label()
        )),
    }
    if manifest.sha256.is_none() {
        report
            .warnings
            .push("plugin.sha256 is not set; a signed manifest must pin the payload's hash".into());
    }
    if manifest.extensions.is_empty() {
        report
            .warnings
            .push("provides.extensions is empty; no file in a folder or archive becomes a page for this plugin".into());
    }
    if manifest.kind == PluginKind::Wasm
        && let Err(error) = check_component(&found, runtime)
    {
        report.errors.push(format!("payload: {error}"));
    }
    report.plugin = Some(found);
    report
}

/// Compiles the payload as it was inspected, from a private copy checked
/// against its hash, and checks its world without running any of it.
fn check_component(found: &Discovered, runtime: &WasmRuntime) -> Result<(), String> {
    let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let store = Store::new(dir.path());
    store
        .admit(&found.payload_path(), found.hash, false)
        .map_err(|error| error.to_string())?;
    let bytes = store.read(found.hash).map_err(|error| error.to_string())?;
    runtime.check(&bytes).map_err(|error| error.to_string())
}

/// A sample file for the conformance runner, with the frame hash its first
/// frame must decode to when the author pins one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fixture {
    /// Its file name, also the name hint.
    pub name: String,
    /// Its bytes.
    pub bytes: Vec<u8>,
    /// [`frame_hash`] of the expected full decode.
    pub expected: Option<[u8; 32]>,
}

/// One conformance check and how it went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// What was checked.
    pub check: String,
    /// What it found, or why it failed.
    pub result: Result<String, String>,
}

/// Every check the runner made.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConformanceReport {
    /// The checks, in the order they ran.
    pub outcomes: Vec<Outcome>,
}

impl ConformanceReport {
    /// Whether every check passed.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.outcomes.iter().all(|outcome| outcome.result.is_ok())
    }

    fn record(&mut self, check: impl Into<String>, result: Result<String, String>) {
        self.outcomes.push(Outcome {
            check: check.into(),
            result,
        });
    }
}

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

const FULL: DecodeRequest = DecodeRequest {
    index: 0,
    target: DecodeTarget::Full,
};

/// Starts the plugin in `dir` as if its request were approved, from a
/// private store, and runs the PLAN §6.7 checks that apply to a
/// third-party plugin on `fixtures`: identity, pure probes, deterministic
/// decodes that match pinned frame hashes, and typed failures on truncated
/// and empty input that leave the provider working.
///
/// # Errors
///
/// Why the plugin could not be started at all.
pub fn conform(
    dir: &Path,
    fixtures: &[Fixture],
    runtime: Arc<WasmRuntime>,
) -> Result<ConformanceReport, String> {
    let found = inspect(dir, RootKind::CommandLine).map_err(|error| error.to_string())?;
    let manifest = &found.manifest;
    let store_dir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let store = Store::new(store_dir.path());
    store
        .admit(
            &found.payload_path(),
            found.hash,
            manifest.kind == PluginKind::Native,
        )
        .map_err(|error| error.to_string())?;
    let provider = Loader::new()
        .with_wasm(runtime)
        .start(manifest.kind, &store, found.hash, &manifest.requested)
        .map_err(|error| error.to_string())?;
    // The payload's own list; once loaded, Leafturn lists the manifest's.
    let extensions = provider.info().extensions.clone();
    let mut report = ConformanceReport::default();
    let mut provider = match Granted::new(
        provider,
        &manifest.id,
        manifest.requested.clone(),
        manifest.extensions.clone(),
    ) {
        Ok(provider) => {
            report.record("identity", Ok(format!("reports {}", manifest.id)));
            provider
        }
        Err(error) => {
            report.record("identity", Err(error.to_string()));
            return Ok(report);
        }
    };
    report.record(
        "extensions",
        if extensions == manifest.extensions {
            Ok(extensions.join(", "))
        } else {
            Err(format!(
                "the payload lists [{}], the manifest [{}]",
                extensions.join(", "),
                manifest.extensions.join(", ")
            ))
        },
    );
    for fixture in fixtures {
        check_fixture(&mut provider, fixture, &mut report);
    }
    let empty = provider
        .probe(&[], None)
        .map_err(|error| format!("probe failed: {error}"))
        .and_then(|_| survives(&mut provider, Vec::new()));
    report.record("empty input", empty);
    Ok(report)
}

/// Decodes `bytes` expecting either a frame or a typed failure, never a
/// trap or a crash.
fn survives(provider: &mut Granted, bytes: Vec<u8>) -> Result<String, String> {
    match decode(
        provider,
        Box::new(MemorySource(bytes.into())),
        FULL,
        u64::MAX,
    ) {
        Ok(_) => Ok("decodes".into()),
        Err(ProviderError::WorkerGone) => Err("the provider trapped or crashed".into()),
        Err(error) => Ok(format!("fails typed: {error}")),
    }
}

fn check_fixture(provider: &mut Granted, fixture: &Fixture, report: &mut ConformanceReport) {
    let head = &fixture.bytes[..fixture.bytes.len().min(MAX_PROBE_HEAD)];
    let probe = probe_is_pure(provider, head, Some(&fixture.name))
        .map_err(|violation| violation.to_string())
        .and_then(|verdict| {
            if verdict.score == 0 {
                Err("does not recognise its own sample".into())
            } else {
                Ok(format!("score {}", verdict.score))
            }
        });
    report.record(format!("probe {}", fixture.name), probe);
    let source = || Box::new(MemorySource(fixture.bytes.clone().into()));
    let decoded = decode(provider, source(), FULL, u64::MAX)
        .and_then(|first| decode(provider, source(), FULL, u64::MAX).map(|second| (first, second)))
        .map_err(|error| error.to_string())
        .and_then(|(first, second)| {
            let hash = frame_hash(&first);
            if hash != frame_hash(&second) {
                return Err("two decodes of the same bytes differ".into());
            }
            match fixture.expected {
                Some(expected) if expected != hash => Err(format!(
                    "frame hash {} differs from the expected {}",
                    hex(&hash),
                    hex(&expected)
                )),
                _ => Ok(format!(
                    "{}x{} {:?}, frame hash {}",
                    first.shape.width,
                    first.shape.height,
                    first.shape.format,
                    hex(&hash)
                )),
            }
        });
    report.record(format!("decode {}", fixture.name), decoded);
    let truncated = fixture.bytes[..fixture.bytes.len() / 2].to_vec();
    let after = survives(provider, truncated).and_then(|outcome| {
        match provider.probe(head, Some(&fixture.name)) {
            Ok(verdict) if verdict.score > 0 => Ok(outcome),
            Ok(_) => Err("stops recognising its sample after a failure".into()),
            Err(error) => Err(format!("probe after a failure: {error}")),
        }
    });
    report.record(format!("truncated {}", fixture.name), after);
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::plugins::discovery::tests::{plugin, wasm_plugin};
    use crate::plugins::manifest::tests::wasm_manifest;
    use crate::plugins::manifest::{MANIFEST_FILE, SIGNATURE_FILE};
    use crate::plugins::testing::TestKey;
    use crate::plugins::trust::KeyOrigin;

    fn runtime() -> Arc<WasmRuntime> {
        WasmRuntime::new(None).unwrap()
    }

    #[test]
    fn an_unreadable_directory_reports_why() {
        let dir = tempfile::tempdir().unwrap();
        let report = validate(dir.path(), &TrustStore::default(), &runtime());
        assert!(!report.passed());
        assert_eq!(report.errors, ["leafturn-plugin.toml is missing"]);
        assert_eq!(report.plugin, None);
        assert!(
            conform(dir.path(), &[], runtime())
                .unwrap_err()
                .contains("is missing")
        );
    }

    #[test]
    fn the_validator_compiles_without_running_and_names_what_blocks() {
        let dir = tempfile::tempdir().unwrap();
        wasm_plugin(dir.path(), "org.leafturn.fake", b"(component)");
        let report = validate(dir.path(), &TrustStore::default(), &runtime());
        assert!(!report.passed());
        assert_eq!(
            report.errors,
            [
                "Only plugins signed by a key Leafturn ships may use org.leafturn or IDs under org.leafturn.",
                "payload: missing export lt:format/provider"
            ]
        );
        assert!(
            report.notes[0]
                .starts_with("org.leafturn.fake 1.2.0 (Test plugin, wasm plugin, API 1.0)")
        );
        assert!(report.notes[1].starts_with("payload plugin.wasm: 11 bytes, SHA-256 "));
        assert!(
            report
                .notes
                .iter()
                .any(|note| note.starts_with("unsigned: Leafturn lists it as Unsigned Wasm"))
        );
        assert_eq!(
            report.warnings,
            ["plugin.sha256 is not set; a signed manifest must pin the payload's hash"]
        );
    }

    #[test]
    fn signatures_and_settings_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let payload = b"(component)";
        let manifest = wasm_manifest("org.example.a", "plugin.wasm")
            .replace(
                "license = \"MIT\"",
                &format!(
                    "license = \"MIT\"\nsha256 = \"{}\"",
                    crate::plugins::PayloadHash::of(payload)
                ),
            )
            .replace("extensions = [\"tst\"]", "extensions = []")
            + "\n[[settings]]\nkey = \"k\"\nlabel = \"K\"\ntype = \"bool\"\ndefault = true\n";
        plugin(dir.path(), &manifest, "plugin.wasm", payload);
        let key = TestKey::new(9);
        fs::write(
            dir.path().join(SIGNATURE_FILE),
            key.sign(manifest.as_bytes()),
        )
        .unwrap();
        let mut trust = TrustStore::default();
        let report = validate(dir.path(), &trust, &runtime());
        assert!(
            report
                .notes
                .iter()
                .any(|note| note.contains("does not hold"))
        );
        trust
            .add("Example", &key.public(), KeyOrigin::Pinned)
            .unwrap();
        let report = validate(dir.path(), &trust, &runtime());
        assert!(report.notes.contains(&"signed by Example".to_owned()));
        assert!(report.notes.contains(&"settings: 1".to_owned()));
        assert_eq!(
            report.warnings,
            [
                "provides.extensions is empty; no file in a folder or archive becomes a page for this plugin"
            ]
        );
        fs::write(
            dir.path().join(MANIFEST_FILE),
            manifest.replace("Test plugin", "Changed"),
        )
        .unwrap();
        let report = validate(dir.path(), &trust, &runtime());
        assert!(report.errors[0].starts_with("The signature does not verify"));
    }

    #[test]
    fn a_payload_that_does_not_start_fails_the_runner() {
        let dir = tempfile::tempdir().unwrap();
        wasm_plugin(dir.path(), "org.example.a", b"not wasm");
        let error = conform(dir.path(), &[], runtime()).unwrap_err();
        assert!(
            error.starts_with("the component did not load: compile failed"),
            "{error}"
        );
    }

    #[test]
    fn reports_pass_only_when_every_check_passes() {
        let mut report = ConformanceReport::default();
        assert!(report.passed());
        report.record("a", Ok("fine".into()));
        assert!(report.passed());
        report.record("b", Err("broken".into()));
        assert!(!report.passed());
        assert_eq!(hex(&[0xab; 32]), "ab".repeat(32));
    }
}
