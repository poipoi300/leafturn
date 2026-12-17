//! Developer tooling for code generation, locale conversion, packaging and test fixtures.
//! May use headless format and model crates. Product crates must not depend on xtask.

pub mod csharp;
pub mod gates;
pub mod i18n;
pub mod import;
pub mod ledger;
pub mod linux;
mod luau;
mod macos;
pub mod oracle;
pub mod plugin;
pub mod repro;
mod windows;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use ledger::generate::{
    self, GenerateError, LEDGER_PATH, Outputs, Reference, SCHEMA_PATH, SEED_PATH,
};
use ledger::registered;
use ledger::validate::{self, Workspace, WorkspaceError};

/// How to invoke the tasks.
pub const USAGE: &str = "usage: cargo run -p xtask -- ledger <generate|check|validate> [--ref <NeeView checkout>]
       cargo run -p xtask -- ledger registered <nextest list>
       cargo run -p xtask -- import-dry-run <profile dir | backup.nvzip> [--map '<windows prefix>=<native path>']... [--probe]
       cargo run -p xtask -- oracle-fixtures [output directory]
       cargo run -p xtask -- oracle-verify-fixtures <fixtures directory>
       cargo run -p xtask -- oracle-decode <trace directory> <manifest.json>
       cargo run -p xtask -- oracle-check
       cargo run -p xtask -- oracle-compare <trace-a directory> <trace-b directory> <manifest.json>
       cargo run -p xtask -- restext2ftl [--check] [--ref <NeeView checkout>]
       cargo run -p xtask -- luau-definitions [--check]
       cargo run -p xtask -- plugin validate <dir> [--key <minisign.pub>]...
       cargo run -p xtask -- plugin conformance <dir> <sample>[=<frame sha256>]...
       cargo run -p xtask -- plugin componentize <core.wasm> <component.wasm>
       cargo run -p xtask -- plugin sync-wit
       cargo run -p xtask -- windows-stage <lt-app.exe> <new output dir> <product GUID>
       cargo run -p xtask -- gates seed --library <path> --book <path>
       cargo run -p xtask -- gates upgrade --library <path> --book <path>
       cargo run -p xtask -- linux-check
       cargo run -p xtask -- linux-package --bin-dir <dir> --out <dir> [--gpg-home <dir>] [--key <id>] [--mtime <unix time>]
       cargo run -p xtask -- linux-verify <release dir> --fingerprint <fpr> [--gpg-home <dir>] [--install <empty prefix>]
       cargo run -p xtask -- linux-notices <output file>
       cargo run -p xtask -- linux-flatpak-sources
       cargo run -p xtask -- macos-check
       cargo run -p xtask -- macos-notices <output file>
       cargo run -p xtask -- macos-stage <bin dir> <image dir> <third-party notices>
       cargo run -p xtask -- repro-check [--rev <git rev>] [--work-dir <dir>] [--jobs <n>] [--bin <name>]... [--keep] [--rustc-wrapper <path>]
       cargo run -p xtask -- repro-env [--target-dir <dir>] [--epoch <seconds>]

  ledger generate      extract ledger/neeview-46.3.toml and the importer schema from the reference checkout
  ledger check         regenerate in memory and fail if the checked-in files differ
  ledger validate      check the checked-in ledger against the rules in ledger/README.md
  ledger registered    check the ledger's test IDs against `cargo nextest list --message-format json`
  import-dry-run       stage a NeeView profile or backup and print what an import would do
  oracle-fixtures      generate the synthetic books and their manifest (default: fixtures/oracle)
  oracle-verify-fixtures  verify every fixture archive and folder tree against manifest.json
  oracle-decode        check capture fingerprints and decode the visible pages to decoded.json
  oracle-check         validate all oracle cases against NeeView 46.3 schema, trace coverage and ledger claims
  oracle-compare       verify two command-layer capture runs match across steps, pixels, History.json and UserSetting.json
  restext2ftl          convert NeeView's nine .restext languages into crates/lt-i18n/locales;
                       --check regenerates in memory and fails if the checked-in bundles differ
  luau-definitions     generate the SDK's Luau editor definitions; --check checks for drift
  plugin validate      check a plugin directory as Leafturn's discovery and review would
  plugin conformance   run the conformance checks on the plugin's sample files
  plugin componentize  wrap a wasm32-unknown-unknown build as an lt:format component
  plugin sync-wit      copy wit/lt-format@1 to the SDK
  windows-stage       stage WiX source and a Windows portable ZIP
  gates seed           write a version-1 library using the catalog's native path key
  gates upgrade        open a library with the catalog and require history and bookmarks to survive
  linux-check          hold the desktop entry, AppStream metadata and Flatpak manifest to packaging/linux/release.toml
  linux-package        build the signed Linux tarball, SHA256SUMS and their detached signatures
  linux-verify         check a Linux release's signatures, checksums and members, optionally installing it
  linux-notices        write the third-party notices for the shipped programs
  linux-flatpak-sources  write the offline crate sources flatpak-builder needs from Cargo.lock
  macos-check           validate the Apple Silicon bundle and its distribution signing inputs
  macos-notices         write the third-party notices for the Apple Silicon reader
  macos-stage           stage an unsigned Leafturn.app in the disk image source directory
  repro-check          build the release binaries from two clean checkouts of different path lengths and compare their bytes
  repro-env            print the variables a reproducible release build runs under, as NAME=value lines

The reference checkout defaults to ref/NeeView (scripts/fetch-neeview-ref.sh).";

/// A task that did not complete.
#[derive(Debug, thiserror::Error)]
pub enum TaskError {
    /// The arguments name no task.
    #[error("{0}\n\n{USAGE}")]
    Usage(String),
    /// A workspace file could not be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// The ledger could not be generated.
    #[error(transparent)]
    Generate(#[from] GenerateError),
    /// The workspace facts could not be read.
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    /// The ledger breaks its rules.
    #[error("{} ledger rule violation(s):\n{}", .0.len(), .0.join("\n"))]
    Invalid(Vec<String>),
    /// Checked-in files differ from what the generator produces.
    #[error("generated files are stale; run `cargo run -p xtask -- ledger generate`:\n{}", .0.join("\n"))]
    Stale(Vec<String>),
    /// The test list or the ledger could not be read.
    #[error(transparent)]
    Registered(#[from] registered::RegisteredError),
    /// The import dry run failed.
    #[error(transparent)]
    Import(#[from] import::ImportCliError),
    /// An oracle task failed.
    #[error(transparent)]
    Oracle(#[from] oracle::Error),
    /// Checked-in language bundles differ from what the converter produces.
    #[error("language bundles are stale; run `cargo run -p xtask -- restext2ftl`:\n{}", .0.join("\n"))]
    StaleBundles(Vec<String>),
    /// The language bundles could not be converted.
    #[error(transparent)]
    I18n(#[from] i18n::ConvertError),
    /// The config schema cannot describe a field exposed by the script fixtures.
    #[error("cannot generate nv.Config.{path}: {reason}")]
    LuauSetting {
        /// The dotted setting path.
        path: &'static str,
        /// Why the setting cannot be represented.
        reason: &'static str,
    },
    /// The checked-in editor definitions differ from the command and config bindings.
    #[error(
        "Luau definitions are stale; run `cargo run --locked -p xtask -- luau-definitions`:\n{0}"
    )]
    StaleLuau(String),
    /// A plugin task failed.
    #[error(transparent)]
    Plugin(#[from] plugin::PluginCliError),
    /// A release-gate task failed.
    #[error(transparent)]
    Gate(#[from] gates::Error),
    /// A reproducible-build task failed.
    #[error(transparent)]
    Repro(#[from] repro::Error),
    /// A Linux release task failed.
    #[error(transparent)]
    Linux(#[from] linux::Error),
    /// The macOS release inputs could not be used.
    #[error("macOS packaging: {0}")]
    Macos(String),
    /// Windows release staging could not complete.
    #[error("{0}")]
    Windows(String),
}

/// The lower-case hexadecimal SHA-256 of `bytes`.
pub(crate) fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Writes `bytes` to `path`, creating the directories that hold it.
pub(crate) fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> TaskError + '_ {
    move |source| TaskError::Io {
        path: path.display().to_string(),
        source,
    }
}

fn read(path: &Path) -> Result<String, TaskError> {
    fs::read_to_string(path).map_err(io(path))
}

fn valid(ledger: &str, root: &Path) -> Result<(), TaskError> {
    let violations = validate::validate(ledger, &Workspace::load(root)?)?;
    if violations.is_empty() {
        Ok(())
    } else {
        Err(TaskError::Invalid(violations))
    }
}

fn regenerate(root: &Path, reference: &Path) -> Result<Outputs, TaskError> {
    let reference = Reference::load(reference).map_err(GenerateError::from)?;
    let outputs = generate::generate(&reference, &read(&root.join(SEED_PATH))?)?;
    valid(&outputs.ledger, root)?;
    Ok(outputs)
}

/// The first line at which a checked-in file differs from its generated form.
/// Line endings are not compared, so a CRLF checkout is not drift.
fn drift(path: &str, generated: &str, checked_in: &str) -> Option<String> {
    let mut theirs = checked_in.lines();
    for (index, ours) in generated.lines().enumerate() {
        if theirs.next() != Some(ours) {
            return Some(format!("{path}: line {} differs or is missing", index + 1));
        }
    }
    theirs
        .next()
        .map(|_| format!("{path}: has lines the generator does not produce"))
}

/// Runs the task named by `args` against the workspace at `root`, reporting to `out`.
pub fn run(args: &[String], root: &Path, out: &mut dyn Write) -> Result<(), TaskError> {
    match args.split_first() {
        Some((task, rest)) if task == "import-dry-run" => return Ok(import::run(rest, out)?),
        Some((task, rest)) if task == "plugin" => return Ok(plugin::run(rest, root, out)?),
        Some((task, rest)) if task == "windows-stage" => {
            return windows::run(rest, root, out);
        }
        _ => {}
    }
    if let Some((task, rest)) = args.split_first()
        && task == "gates"
    {
        return Ok(gates::run(rest, out)?);
    }
    if let Some((task, rest)) = args.split_first()
        && matches!(task.as_str(), "repro-check" | "repro-env")
    {
        return Ok(repro::run(task, rest, root, out)?);
    }
    if let Some((task, rest)) = args.split_first()
        && task.starts_with("oracle-")
    {
        return Ok(oracle::run(task, rest, root, out)?);
    }
    if let Some((task, rest)) = args.split_first()
        && task.starts_with("linux-")
    {
        let done = linux::run(task, rest, root, out)?;
        return writeln!(out, "{done}").map_err(io(Path::new("<output>")));
    }
    if let Some((task, rest)) = args.split_first()
        && task.starts_with("macos-")
    {
        let done = macos::run(task, rest, root)?;
        return writeln!(out, "{done}").map_err(io(Path::new("<output>")));
    }
    let mut reference = root.join("ref/NeeView");
    let mut words = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--ref" {
            let value = rest
                .next()
                .ok_or_else(|| TaskError::Usage("`--ref` needs a path".to_owned()))?;
            reference = PathBuf::from(value);
        } else {
            words.push(arg.as_str());
        }
    }
    let report = |out: &mut dyn Write, line: String| {
        writeln!(out, "{line}").map_err(io(Path::new("<output>")))
    };
    match words.as_slice() {
        ["ledger", "generate"] => {
            let outputs = regenerate(root, &reference)?;
            for (path, text) in [
                (LEDGER_PATH, &outputs.ledger),
                (SCHEMA_PATH, &outputs.schema),
            ] {
                let path = root.join(path);
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).map_err(io(parent))?;
                }
                fs::write(&path, text).map_err(io(&path))?;
            }
            report(
                out,
                format!(
                    "wrote {LEDGER_PATH} ({} rows) and {SCHEMA_PATH}",
                    outputs.ledger.matches("[[rows]]").count()
                ),
            )
        }
        ["ledger", "check"] => {
            let outputs = regenerate(root, &reference)?;
            let files = [
                (LEDGER_PATH, &outputs.ledger),
                (SCHEMA_PATH, &outputs.schema),
            ];
            let mut stale = Vec::new();
            for (path, generated) in files {
                stale.extend(drift(path, generated, &read(&root.join(path))?));
            }
            if !stale.is_empty() {
                return Err(TaskError::Stale(stale));
            }
            report(
                out,
                format!(
                    "{LEDGER_PATH} and {SCHEMA_PATH} match the reference checkout and the seed"
                ),
            )
        }
        ["ledger", "validate"] => {
            valid(&read(&root.join(LEDGER_PATH))?, root)?;
            report(out, format!("{LEDGER_PATH} satisfies the ledger rules"))
        }
        ["ledger", "registered", listing] => {
            let ledger = read(&root.join(LEDGER_PATH))?;
            let missing = registered::unregistered(&ledger, &read(&root.join(listing))?)?;
            if !missing.is_empty() {
                return Err(TaskError::Invalid(missing));
            }
            report(
                out,
                format!("every Rust test {LEDGER_PATH} cites is one {listing} runs"),
            )
        }
        ["restext2ftl"] => {
            let outputs = i18n::convert(&i18n::Reference::load(&reference)?)?;
            i18n::write(root, &outputs)?;
            let counts: Vec<String> = outputs
                .iter()
                .map(|output| format!("{} ({} messages)", output.path, output.messages))
                .collect();
            report(out, format!("wrote {}", counts.join(", ")))
        }
        ["restext2ftl", "--check"] => {
            let outputs = i18n::convert(&i18n::Reference::load(&reference)?)?;
            let mut stale = Vec::new();
            for output in &outputs {
                stale.extend(drift(
                    &output.path,
                    &output.text,
                    &read(&root.join(&output.path))?,
                ));
            }
            stale.extend(
                i18n::extra_files(root, &outputs)?
                    .into_iter()
                    .map(|path| format!("{path}: not produced by the converter")),
            );
            if !stale.is_empty() {
                return Err(TaskError::StaleBundles(stale));
            }
            report(
                out,
                format!(
                    "{} bundles in {} match the reference checkout",
                    outputs.len(),
                    i18n::LOCALES_DIR
                ),
            )
        }
        ["luau-definitions"] | ["luau-definitions", "--check"] => {
            luau::run(root, words.len() == 2, out)
        }
        [] => Err(TaskError::Usage("no task given".to_owned())),
        other => Err(TaskError::Usage(format!(
            "unknown task `{}`",
            other.join(" ")
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::generate::tests::{ENGLISH, SEED, reference_files};
    use crate::ledger::validate::tests::{fixture, package};

    fn workspace(name: &str) -> (crate::ledger::validate::tests::Fixture, PathBuf) {
        let fixture = fixture(name);
        let root = fixture.workspace.root.clone();
        fs::create_dir_all(root.join("crates/lt-settings/src")).unwrap();
        fs::write(
            root.join("crates/lt-settings/Cargo.toml"),
            package("lt-settings"),
        )
        .unwrap();
        fs::write(root.join("crates/lt-settings/src/lib.rs"), "").unwrap();
        fs::create_dir_all(root.join("ledger")).unwrap();
        fs::write(root.join(SEED_PATH), SEED).unwrap();
        let reference = root.join("ref/NeeView");
        for (path, text) in reference_files() {
            let path = reference.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        fs::create_dir_all(reference.join("NeeView/Languages")).unwrap();
        fs::write(reference.join("NeeView/Languages/en.restext"), ENGLISH).unwrap();
        fs::write(
            reference.join("NeeView/Languages/shared.restext"),
            "NoneCommand=@Word.None\n",
        )
        .unwrap();
        fs::write(reference.join("LICENSE.md"), "Copyright (c) Someone\n").unwrap();
        (fixture, root)
    }

    pub(super) fn task(root: &Path, words: &[&str]) -> Result<String, String> {
        let args: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        let mut out = Vec::new();
        run(&args, root, &mut out)
            .map(|()| String::from_utf8(out).unwrap())
            .map_err(|error| error.to_string())
    }

    #[test]
    fn generate_writes_files_that_check_and_validate_accept() {
        let (_fixture, root) = workspace("run-generate");
        let wrote = task(&root, &["ledger", "generate"]).unwrap();
        assert!(
            wrote.starts_with("wrote ledger/neeview-46.3.toml (")
                && wrote.contains("rows) and crates/lt-settings/data/"),
            "{wrote}"
        );
        assert!(root.join(SCHEMA_PATH).is_file());
        assert!(
            task(&root, &["ledger", "check"])
                .unwrap()
                .contains("match the reference checkout")
        );
        assert!(
            task(&root, &["ledger", "validate"])
                .unwrap()
                .contains("satisfies the ledger rules")
        );
        let explicit = root.join("ref/NeeView").display().to_string();
        assert!(task(&root, &["ledger", "check", "--ref", &explicit]).is_ok());
    }

    #[test]
    fn check_reports_drift_but_ignores_line_endings() {
        let (_fixture, root) = workspace("run-check");
        task(&root, &["ledger", "generate"]).unwrap();
        let ledger = fs::read_to_string(root.join(LEDGER_PATH)).unwrap();
        fs::write(root.join(LEDGER_PATH), ledger.replace('\n', "\r\n")).unwrap();
        assert!(task(&root, &["ledger", "check"]).is_ok());
        fs::write(
            root.join(LEDGER_PATH),
            ledger.replacen("tier = \"P0\"", "tier = \"P3\"", 1),
        )
        .unwrap();
        let stale = task(&root, &["ledger", "check"]).unwrap_err();
        assert!(
            stale.contains("generated files are stale")
                && stale.contains("ledger/neeview-46.3.toml: line "),
            "{stale}"
        );
        fs::write(root.join(LEDGER_PATH), format!("{ledger}\n# extra\n")).unwrap();
        assert!(
            task(&root, &["ledger", "check"])
                .unwrap_err()
                .contains("has lines the generator does not produce")
        );
        fs::write(root.join(LEDGER_PATH), ledger.lines().next().unwrap()).unwrap();
        assert!(
            task(&root, &["ledger", "check"])
                .unwrap_err()
                .contains("line 2 differs or is missing")
        );
    }

    #[test]
    fn registered_holds_cited_tests_to_a_nextest_list() {
        use crate::ledger::model::{self, Tier, tests::row};

        let (_fixture, root) = workspace("run-registered");
        let mut cited = row("cmd.Next", Tier::P0);
        cited.tests = vec!["test:lt-core::next_turns".to_owned()];
        fs::write(root.join(LEDGER_PATH), model::render("", &[cited])).unwrap();
        let listing = |testcases: &str| {
            let text = format!(
                r#"{{ "rust-suites": {{ "lt-core": {{ "package-name": "lt-core", "testcases": {{ {testcases} }} }} }} }}"#
            );
            fs::write(root.join("list.json"), text).unwrap();
            task(&root, &["ledger", "registered", "list.json"])
        };
        assert_eq!(
            listing(
                r#""deep::next_turns": { "ignored": false, "filter-match": { "status": "matches" } }"#
            )
            .unwrap(),
            "every Rust test ledger/neeview-46.3.toml cites is one list.json runs\n"
        );
        let unregistered = listing("").unwrap_err();
        assert!(
            unregistered.contains(
                "cmd.Next: `test:lt-core::next_turns` is not a test the harness registers"
            ),
            "{unregistered}"
        );
        fs::write(root.join("list.json"), "not json").unwrap();
        assert!(
            task(&root, &["ledger", "registered", "list.json"])
                .unwrap_err()
                .starts_with("not a nextest test list: ")
        );
        assert!(
            task(&root, &["ledger", "registered", "absent.json"])
                .unwrap_err()
                .contains("absent.json: ")
        );
    }

    #[test]
    fn rule_violations_and_missing_inputs_fail_the_task() {
        let (_fixture, root) = workspace("run-errors");
        assert!(
            task(&root, &["ledger", "validate"])
                .unwrap_err()
                .contains("neeview-46.3.toml: ")
        );
        task(&root, &["ledger", "generate"]).unwrap();
        let ledger = fs::read_to_string(root.join(LEDGER_PATH)).unwrap();
        fs::write(
            root.join(LEDGER_PATH),
            ledger.replace("pending = \"phase-1\"\n", ""),
        )
        .unwrap();
        let invalid = task(&root, &["ledger", "validate"]).unwrap_err();
        assert!(
            invalid.contains(
                "ledger rule violation(s):\ncmd.Go: P0 row needs a test id or `status.pending`"
            ),
            "{invalid}"
        );
        fs::write(
            root.join(SEED_PATH),
            SEED.replace("owner = \"lt-core\"", "owner = \"nv-core\""),
        )
        .unwrap();
        assert!(
            task(&root, &["ledger", "generate"])
                .unwrap_err()
                .contains("owner `nv-core` is not a workspace crate")
        );
        fs::remove_file(root.join(SEED_PATH)).unwrap();
        assert!(
            task(&root, &["ledger", "generate"])
                .unwrap_err()
                .contains("seed-46.3.toml: ")
        );
        let absent = root.join("absent").display().to_string();
        assert!(
            task(&root, &["ledger", "check", "--ref", &absent])
                .unwrap_err()
                .contains("absent")
        );
        fs::remove_file(root.join("forge.project.toml")).unwrap();
        assert!(
            task(&root, &["ledger", "validate"])
                .unwrap_err()
                .contains("forge.project.toml: ")
        );
    }

    #[test]
    fn unknown_tasks_print_usage() {
        let root = Path::new(".");
        assert!(
            task(root, &[])
                .unwrap_err()
                .starts_with("no task given\n\nusage: cargo run -p xtask")
        );
        assert!(
            task(root, &["ledger", "frobnicate"])
                .unwrap_err()
                .starts_with("unknown task `ledger frobnicate`")
        );
        assert!(
            task(root, &["ledger", "check", "--ref"])
                .unwrap_err()
                .starts_with("`--ref` needs a path")
        );
    }

    #[test]
    fn import_dry_run_is_dispatched_with_its_own_arguments() {
        let root = Path::new(".");
        assert!(
            task(root, &["import-dry-run"])
                .unwrap_err()
                .starts_with("usage: import-dry-run")
        );
        let profile = tempfile::tempdir().unwrap();
        fs::write(
            profile.path().join("QuicAccess.json"),
            r#"{ "Format": "NeeView.QuickAccess/46.3.0", "Items": [{ "Path": "D:\\Manga" }] }"#,
        )
        .unwrap();
        let report = task(root, &["import-dry-run", profile.path().to_str().unwrap()]).unwrap();
        assert!(report.contains("  quick access entries: 1"), "{report}");
    }
}
