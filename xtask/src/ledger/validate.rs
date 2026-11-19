//! The ledger rules that CI enforces on the checked-in file.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::model::{Ledger, PLATFORMS, Row, Tier};

/// The latest milestone a row of each tier may be pending on.
pub const DEADLINES: [(Tier, &str); 2] = [(Tier::P0, "phase-1"), (Tier::P1, "phase-2")];

/// A roadmap milestone from `forge.project.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Milestone {
    /// Stable milestone ID.
    pub id: String,
    /// Whether the milestone is complete.
    pub done: bool,
}

#[derive(Deserialize)]
struct Forge {
    v1: ForgeV1,
}

#[derive(Deserialize)]
struct ForgeV1 {
    milestones: Vec<Milestone>,
}

#[derive(Deserialize)]
struct Manifest {
    workspace: Option<ManifestWorkspace>,
    package: Option<ManifestPackage>,
    lib: Option<ManifestTarget>,
    #[serde(default)]
    bin: Vec<ManifestTarget>,
    #[serde(default)]
    test: Vec<ManifestTarget>,
}

/// A `[lib]`, `[[bin]]` or `[[test]]` table; only an explicit root file matters here.
#[derive(Deserialize)]
struct ManifestTarget {
    path: Option<String>,
}

#[derive(Deserialize)]
struct ManifestWorkspace {
    members: Vec<String>,
}

#[derive(Deserialize)]
struct ManifestPackage {
    name: String,
    #[serde(default = "enabled")]
    autobins: bool,
    #[serde(default = "enabled")]
    autotests: bool,
}

fn enabled() -> bool {
    true
}

/// Failure to read the workspace facts the rules need.
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    /// A file or directory could not be read.
    #[error("{path}: {source}")]
    Io {
        /// What was being read.
        path: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// A manifest is not valid TOML of the expected shape.
    #[error("{path}: {source}")]
    Toml {
        /// The manifest.
        path: String,
        /// Underlying error.
        source: toml::de::Error,
    },
    /// A member crate's source file is not valid Rust.
    #[error("{path}: {source}")]
    Rust {
        /// The source file.
        path: String,
        /// Underlying error.
        source: syn::Error,
    },
    /// The root manifest has no `[workspace]` table or a member has no `[package]`.
    #[error("{path}: missing `[{table}]`")]
    Shape {
        /// The manifest.
        path: String,
        /// The absent table.
        table: &'static str,
    },
}

/// The workspace facts ledger rows refer to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    /// Workspace root.
    pub root: PathBuf,
    /// Member crates by package name.
    pub crates: BTreeMap<String, Member>,
    /// Roadmap milestones in roadmap order.
    pub milestones: Vec<Milestone>,
}

/// A workspace member crate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    /// Root source files of its library, binary and test targets.
    pub targets: BTreeSet<PathBuf>,
}

fn read(path: &Path) -> Result<String, WorkspaceError> {
    fs::read_to_string(path).map_err(io(path))
}

fn parse<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, WorkspaceError> {
    toml::from_str(&read(path)?).map_err(|source| WorkspaceError::Toml {
        path: path.display().to_string(),
        source,
    })
}

impl Workspace {
    /// Reads member crates from the Cargo manifests and milestones from `forge.project.toml`.
    pub fn load(root: &Path) -> Result<Self, WorkspaceError> {
        let manifest_path = root.join("Cargo.toml");
        let manifest: Manifest = parse(&manifest_path)?;
        let shape = |path: &Path, table| WorkspaceError::Shape {
            path: path.display().to_string(),
            table,
        };
        let workspace = manifest
            .workspace
            .ok_or_else(|| shape(&manifest_path, "workspace"))?;
        let mut directories = Vec::new();
        for member in workspace.members {
            match member.strip_suffix("/*") {
                Some(parent) => {
                    let parent = root.join(parent);
                    for entry in fs::read_dir(&parent).map_err(io(&parent))? {
                        let path = entry.map_err(io(&parent))?.path();
                        if path.join("Cargo.toml").is_file() {
                            directories.push(path);
                        }
                    }
                }
                None => directories.push(root.join(member)),
            }
        }
        let mut crates = BTreeMap::new();
        for directory in directories {
            let path = directory.join("Cargo.toml");
            let mut manifest: Manifest = parse(&path)?;
            let package = manifest
                .package
                .take()
                .ok_or_else(|| shape(&path, "package"))?;
            let targets = target_roots(&directory, manifest, &package)?;
            crates.insert(package.name, Member { targets });
        }
        let forge: Forge = parse(&root.join("forge.project.toml"))?;
        Ok(Self {
            root: root.to_owned(),
            crates,
            milestones: forge.v1.milestones,
        })
    }

    /// Names of the tests a member crate runs on every lane: functions with
    /// a `test` attribute, in a source file that a library, binary or test
    /// target reaches through `mod` declarations, not ignored, and with no
    /// `cfg_attr` or `cfg` other than `cfg(test)` on them or on a module
    /// above them. Files are parsed, so a name in a comment or string, in a
    /// file no target includes, or in a module that is compiled out, is not
    /// a test.
    fn test_names(&self, name: &str) -> Result<Option<BTreeSet<String>>, WorkspaceError> {
        let Some(member) = self.crates.get(name) else {
            return Ok(None);
        };
        let mut tests = BTreeSet::new();
        for root in &member.targets {
            collect_tests(root, &mut tests)?;
        }
        Ok(Some(tests))
    }
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> WorkspaceError + '_ {
    move |source| WorkspaceError::Io {
        path: path.display().to_string(),
        source,
    }
}

/// The root source files of a crate's library, binary and test targets: any
/// `path` the manifest names, plus Cargo's conventional locations unless the
/// package turns their discovery off.
fn target_roots(
    directory: &Path,
    manifest: Manifest,
    package: &ManifestPackage,
) -> Result<BTreeSet<PathBuf>, WorkspaceError> {
    let mut roots: BTreeSet<PathBuf> = manifest
        .lib
        .into_iter()
        .chain(manifest.bin)
        .chain(manifest.test)
        .filter_map(|target| target.path)
        .map(|path| directory.join(path))
        .collect();
    let lib = directory.join("src/lib.rs");
    if lib.is_file() {
        roots.insert(lib);
    }
    let main = directory.join("src/main.rs");
    if package.autobins && main.is_file() {
        roots.insert(main);
    }
    for (discovered, folder) in [(package.autobins, "src/bin"), (package.autotests, "tests")] {
        let folder = directory.join(folder);
        if !discovered || !folder.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&folder).map_err(io(&folder))? {
            let path = entry.map_err(io(&folder))?.path();
            let nested = path.join("main.rs");
            if path.extension().is_some_and(|extension| extension == "rs") {
                roots.insert(path);
            } else if nested.is_file() {
                roots.insert(nested);
            }
        }
    }
    Ok(roots)
}

/// Adds the tests of a source file whose out-of-line child modules live
/// beside it: a target root, a `mod.rs`, or a file named by `#[path]`.
fn collect_tests(file: &Path, tests: &mut BTreeSet<String>) -> Result<(), WorkspaceError> {
    let children = file
        .parent()
        .expect("a source file has a parent directory")
        .to_owned();
    collect_file(file, &children, tests)
}

/// Adds the tests of one source file, following its `mod` declarations.
/// `children` is the directory its out-of-line child modules live in.
fn collect_file(
    file: &Path,
    children: &Path,
    tests: &mut BTreeSet<String>,
) -> Result<(), WorkspaceError> {
    let parsed = syn::parse_file(&read(file)?).map_err(|source| WorkspaceError::Rust {
        path: file.display().to_string(),
        source,
    })?;
    let beside = file.parent().expect("a source file has a parent directory");
    collect_items(&parsed.items, beside, children, tests)
}

/// `paths` is the directory a `#[path]` attribute on one of `items` is
/// relative to: the file's own directory at its top level, and `children`
/// inside an inline module.
fn collect_items(
    items: &[syn::Item],
    paths: &Path,
    children: &Path,
    tests: &mut BTreeSet<String>,
) -> Result<(), WorkspaceError> {
    for item in items {
        match item {
            syn::Item::Fn(function) if unconditional(&function.attrs) => {
                let has = |name: &str| {
                    function.attrs.iter().any(|attribute| {
                        attribute
                            .path()
                            .segments
                            .last()
                            .is_some_and(|segment| segment.ident == name)
                    })
                };
                if has("test") && !has("ignore") {
                    tests.insert(function.sig.ident.to_string());
                }
            }
            syn::Item::Mod(module) if unconditional(&module.attrs) => {
                let name = module.ident.to_string();
                let explicit = module.attrs.iter().find_map(|attribute| {
                    let syn::Meta::NameValue(pair) = &attribute.meta else {
                        return None;
                    };
                    let syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(path),
                        ..
                    }) = &pair.value
                    else {
                        return None;
                    };
                    pair.path.is_ident("path").then(|| paths.join(path.value()))
                });
                let nested = children.join(&name);
                if let Some((_, inline)) = &module.content {
                    let directory = explicit.unwrap_or(nested);
                    collect_items(inline, &directory, &directory, tests)?;
                    continue;
                }
                let flat = children.join(format!("{name}.rs"));
                match explicit {
                    Some(file) => collect_tests(&file, tests)?,
                    None if flat.is_file() => collect_file(&flat, &nested, tests)?,
                    None => collect_tests(&nested.join("mod.rs"), tests)?,
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether an item is part of every test run as written: no `cfg` other than
/// `cfg(test)`, and no `cfg_attr`, whose effect depends on the lane.
fn unconditional(attributes: &[syn::Attribute]) -> bool {
    attributes.iter().all(|attribute| {
        let path = attribute.path();
        if path.is_ident("cfg_attr") {
            return false;
        }
        !path.is_ident("cfg")
            || attribute
                .parse_args::<syn::Ident>()
                .is_ok_and(|condition| condition == "test")
    })
}

/// Checks `ledger_text` against the README rules. An empty result means the ledger is valid.
///
/// Every violation names its row, so one run reports all of them.
pub fn validate(ledger_text: &str, workspace: &Workspace) -> Result<Vec<String>, WorkspaceError> {
    let ledger: Ledger = match toml::from_str(ledger_text) {
        Ok(ledger) => ledger,
        Err(error) => return Ok(vec![format!("schema: {}", error.message())]),
    };
    let mut violations = Vec::new();
    let mut ids = BTreeSet::new();
    let mut tests: BTreeMap<String, Option<BTreeSet<String>>> = BTreeMap::new();
    for row in &ledger.rows {
        let mut fail = |message: String| violations.push(format!("{}: {message}", row.id));
        if !ids.insert(row.id.as_str()) {
            fail("duplicate id".to_owned());
        }
        let namespaced = row
            .id
            .split_once('.')
            .is_some_and(|(namespace, name)| !namespace.is_empty() && !name.is_empty());
        if !namespaced {
            fail("id must be `<namespace>.<name>`".to_owned());
        }
        for (field, value) in [("source", &row.source), ("expected", &row.expected)] {
            if value.trim().is_empty() {
                fail(format!("`{field}` is empty"));
            }
        }
        if !workspace.crates.contains_key(&row.owner) {
            fail(format!("owner `{}` is not a workspace crate", row.owner));
        }
        for (field, lanes) in [
            ("platforms", &row.platforms),
            (
                "status.verified_on_platform",
                &row.status.verified_on_platform,
            ),
        ] {
            let unique: BTreeSet<&String> = lanes.iter().collect();
            if unique.len() != lanes.len() {
                fail(format!("`{field}` repeats a lane"));
            }
            for lane in lanes
                .iter()
                .filter(|lane| !PLATFORMS.contains(&lane.as_str()))
            {
                fail(format!("`{field}` names unknown lane `{lane}`"));
            }
        }
        if row.platforms.is_empty() {
            fail("`platforms` is empty".to_owned());
        }
        for lane in row
            .status
            .verified_on_platform
            .iter()
            .filter(|lane| !row.platforms.contains(lane))
        {
            fail(format!("verified on `{lane}`, which is not in `platforms`"));
        }
        for message in evidence_violations(row, &workspace.milestones) {
            fail(message);
        }
        for test in &row.tests {
            if let Some(message) = unresolved(test, workspace, &mut tests)? {
                fail(message);
            }
        }
    }
    Ok(violations)
}

/// The tests-or-pending rule and its bound.
fn evidence_violations(row: &Row, milestones: &[Milestone]) -> Vec<String> {
    let mut violations = Vec::new();
    let deadline = DEADLINES
        .iter()
        .find(|(tier, _)| *tier == row.tier)
        .map(|(_, milestone)| *milestone);
    match (&row.status.pending, row.tests.is_empty(), deadline) {
        (None, true, Some(_)) => {
            violations.push(format!(
                "{} row needs a test id or `status.pending`",
                row.tier.as_str()
            ));
        }
        (Some(_), false, _) => {
            violations.push("has tests, so `status.pending` must be removed".to_owned())
        }
        _ => {}
    }
    if let Some(pending) = &row.status.pending {
        let position = |id: &str| milestones.iter().position(|milestone| milestone.id == id);
        match position(pending) {
            None => violations.push(format!("pending on unknown milestone `{pending}`")),
            Some(index) if milestones[index].done => {
                violations.push(format!(
                    "pending on `{pending}`, which is done: add the test or re-plan the row"
                ));
            }
            Some(index) => {
                if let Some(limit) =
                    deadline.filter(|limit| position(limit).is_none_or(|latest| index > latest))
                {
                    violations.push(format!(
                        "{} row is pending on `{pending}`, later than `{limit}`",
                        row.tier.as_str()
                    ));
                }
            }
        }
    }
    let measured = row.status.behaviour_matches || !row.status.verified_on_platform.is_empty();
    if measured && row.tests.is_empty() {
        violations.push("claims a measured outcome without a test id".to_owned());
    }
    violations
}

fn unresolved(
    test: &str,
    workspace: &Workspace,
    tests: &mut BTreeMap<String, Option<BTreeSet<String>>>,
) -> Result<Option<String>, WorkspaceError> {
    if let Some(trace) = test.strip_prefix("replay:") {
        let plain = !trace.is_empty()
            && trace
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        let path = workspace
            .root
            .join("oracle/traces")
            .join(trace)
            .join("trace.json");
        let found = plain && path.is_file();
        return Ok((!found)
            .then(|| format!("`{test}` does not resolve to oracle/traces/{trace}/trace.json")));
    }
    let Some((name, function)) = test
        .strip_prefix("test:")
        .and_then(|rest| rest.split_once("::"))
    else {
        return Ok(Some(format!(
            "`{test}` is neither `test:<crate>::<fn>` nor `replay:<trace>`"
        )));
    };
    if !tests.contains_key(name) {
        tests.insert(name.to_owned(), workspace.test_names(name)?);
    }
    Ok(match &tests[name] {
        None => Some(format!(
            "`{test}` names `{name}`, which is not a workspace crate"
        )),
        Some(declared) if !declared.contains(function) => Some(format!(
            "`{test}` does not resolve: no test `{function}` that every lane runs in `{name}`"
        )),
        Some(_) => None,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ledger::model::{self, tests::row};

    pub(crate) struct Fixture {
        pub(crate) workspace: Workspace,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.workspace.root).unwrap();
        }
    }

    const FORGE: &str = "[v1]\n[[v1.milestones]]\nid = \"scaffold\"\ndone = true\n[[v1.milestones]]\nid = \"spike-f\"\ndone = false\n\
        [[v1.milestones]]\nid = \"phase-1\"\ndone = false\n[[v1.milestones]]\nid = \"phase-2\"\ndone = false\n[[v1.milestones]]\nid = \"phase-3\"\ndone = false\n";

    pub(crate) fn fixture(name: &str) -> Fixture {
        let root =
            std::env::temp_dir().join(format!("xtask-validate-{name}-{}", std::process::id()));
        fs::create_dir_all(root.join("crates/lt-core/src/deep")).unwrap();
        fs::create_dir_all(root.join("crates/lt-core/target")).unwrap();
        fs::create_dir_all(root.join("crates/not-a-crate")).unwrap();
        fs::create_dir_all(root.join("xtask/src")).unwrap();
        fs::create_dir_all(root.join("oracle/traces/odd-spread")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\", \"xtask\"]\n",
        )
        .unwrap();
        let core = root.join("crates/lt-core");
        for folder in [
            "src/deep/inner",
            "src/deep/side",
            "src/deep/plain",
            "src/bin",
            "tests/suite",
        ] {
            fs::create_dir_all(core.join(folder)).unwrap();
        }
        for (file, text) in [
            (
                "Cargo.toml",
                "[package]\nname = \"lt-core\"\n\n[[test]]\nname = \"odd\"\npath = \"checks/odd.rs\"\n",
            ),
            (
                "src/lib.rs",
                "mod deep;\n#[cfg(any())]\nmod never;\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn in_test_module() {}\n}\n",
            ),
            (
                "src/deep/mod.rs",
                "#[test]\n// plain\nfn next_turns() {}\nfn mix() {}\n// #[test]\n// fn quoted() {}\n#[test]\nfn other() {}\nfn after_other() {}\nconst S: &str = \"fn in_string() {}\";\nconst R: &str = r#\"\n#[test]\nfn in_raw_string() {}\n\"#;\nmod tests {\n    #[tokio::test]\n    async fn nested() {}\n}\n#[test]\n#[ignore]\nfn skipped() {}\n#[cfg(windows)]\n#[test]\nfn windows_only() {}\nmod inner;\n#[path = \"elsewhere.rs\"]\nmod renamed;\n#[cfg_attr(windows, ignore)]\n#[test]\nfn sometimes() {}\n#[path = \"side\"]\nmod inline {\n    mod placed;\n}\nmod plain {\n    #[path = \"deeper.rs\"]\n    mod relocated;\n}\n",
            ),
            (
                "src/deep/inner.rs",
                "mod leaf;\n#[test]\nfn inner_test() {}\n",
            ),
            ("src/deep/inner/leaf.rs", "#[test]\nfn leaf_test() {}\n"),
            ("src/deep/elsewhere.rs", "#[test]\nfn by_path() {}\n"),
            ("src/deep/side/placed.rs", "#[test]\nfn placed_test() {}\n"),
            (
                "src/deep/plain/deeper.rs",
                "#[test]\nfn relocated_test() {}\n",
            ),
            ("src/never.rs", "#[test]\nfn compiled_out() {}\n"),
            ("src/orphan.rs", "#[test]\nfn orphaned() {}\n"),
            (
                "src/bin/tool.rs",
                "#[test]\nfn bin_test() {}\nfn main() {}\n",
            ),
            ("tests/it.rs", "#[test]\nfn integration() {}\n"),
            ("tests/suite/main.rs", "#[test]\nfn suite_test() {}\n"),
        ] {
            fs::write(core.join(file), text).unwrap();
        }
        fs::create_dir_all(core.join("checks")).unwrap();
        fs::write(core.join("checks/odd.rs"), "#[test]\nfn odd_path() {}\n").unwrap();
        fs::write(
            root.join("crates/lt-core/target/stale.rs"),
            "fn built_only() {}\n",
        )
        .unwrap();
        fs::write(
            root.join("xtask/Cargo.toml"),
            "[package]\nname = \"xtask\"\n",
        )
        .unwrap();
        fs::write(root.join("oracle/traces/odd-spread/trace.json"), "{}").unwrap();
        fs::write(root.join("forge.project.toml"), FORGE).unwrap();
        Fixture {
            workspace: Workspace::load(&root).unwrap(),
        }
    }

    fn violations(fixture: &Fixture, rows: &[Row]) -> Vec<String> {
        validate(&model::render("", rows), &fixture.workspace).unwrap()
    }

    fn pending(id: &str, tier: Tier, milestone: &str) -> Row {
        let mut row = row(id, tier);
        row.status.pending = Some(milestone.to_owned());
        row
    }

    #[test]
    fn workspace_lists_member_crates_and_milestones() {
        let fixture = fixture("load");
        assert_eq!(
            fixture.workspace.crates.keys().collect::<Vec<_>>(),
            ["lt-core", "xtask"]
        );
        assert_eq!(
            fixture.workspace.milestones[0],
            Milestone {
                id: "scaffold".to_owned(),
                done: true
            }
        );
        let root = &fixture.workspace.root;
        fs::write(root.join("xtask/Cargo.toml"), "[lib]\n").unwrap();
        assert!(
            Workspace::load(root)
                .unwrap_err()
                .to_string()
                .ends_with("missing `[package]`")
        );
        fs::write(root.join("xtask/Cargo.toml"), "not toml").unwrap();
        assert!(matches!(
            Workspace::load(root),
            Err(WorkspaceError::Toml { .. })
        ));
        fs::write(root.join("Cargo.toml"), "[package]\nname = \"solo\"\n").unwrap();
        assert!(
            Workspace::load(root)
                .unwrap_err()
                .to_string()
                .ends_with("missing `[workspace]`")
        );
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"absent/*\"]\n",
        )
        .unwrap();
        assert!(matches!(
            Workspace::load(root),
            Err(WorkspaceError::Io { .. })
        ));
        fs::remove_file(root.join("Cargo.toml")).unwrap();
        assert!(matches!(
            Workspace::load(root),
            Err(WorkspaceError::Io { .. })
        ));
    }

    #[test]
    fn rows_with_tests_or_a_bounded_pending_milestone_pass() {
        let fixture = fixture("pass");
        let mut tested = row("cmd.Next", Tier::P0);
        tested.tests = vec![
            "test:lt-core::next_turns".to_owned(),
            "replay:odd-spread".to_owned(),
        ];
        tested.status.behaviour_matches = true;
        tested.status.verified_on_platform = vec!["x11".to_owned()];
        let rows = [
            tested,
            pending("cmd.Prev", Tier::P0, "phase-1"),
            pending("cmd.Early", Tier::P0, "spike-f"),
            pending("cfg.A.B", Tier::P1, "phase-2"),
            pending("cfg.A.Later", Tier::P2, "phase-3"),
            row("api.nv.X", Tier::P2),
            row("cfg.Susie.X", Tier::P3),
        ];
        assert_eq!(violations(&fixture, &rows), Vec::<String>::new());
    }

    #[test]
    fn reading_and_library_rows_need_tests_or_pending_but_not_both() {
        let fixture = fixture("evidence");
        let mut both = pending("cmd.Both", Tier::P1, "phase-2");
        both.tests = vec!["test:lt-core::next_turns".to_owned()];
        let rows = [row("cmd.Bare", Tier::P0), row("cfg.Bare", Tier::P1), both];
        assert_eq!(
            violations(&fixture, &rows),
            [
                "cmd.Bare: P0 row needs a test id or `status.pending`",
                "cfg.Bare: P1 row needs a test id or `status.pending`",
                "cmd.Both: has tests, so `status.pending` must be removed",
            ]
        );
    }

    #[test]
    fn pending_is_bounded_by_open_milestones_and_tier_deadlines() {
        let fixture = fixture("pending");
        let rows = [
            pending("a.unknown", Tier::P0, "someday"),
            pending("a.done", Tier::P1, "scaffold"),
            pending("a.late0", Tier::P0, "phase-2"),
            pending("a.late1", Tier::P1, "phase-3"),
        ];
        assert_eq!(
            violations(&fixture, &rows),
            [
                "a.unknown: pending on unknown milestone `someday`",
                "a.done: pending on `scaffold`, which is done: add the test or re-plan the row",
                "a.late0: P0 row is pending on `phase-2`, later than `phase-1`",
                "a.late1: P1 row is pending on `phase-3`, later than `phase-2`",
            ]
        );
        let mut closed = fixture.workspace.clone();
        closed
            .milestones
            .iter_mut()
            .for_each(|milestone| milestone.done |= milestone.id == "phase-1");
        let text = model::render("", &[pending("a.b", Tier::P0, "phase-1")]);
        assert_eq!(
            validate(&text, &closed).unwrap(),
            ["a.b: pending on `phase-1`, which is done: add the test or re-plan the row"]
        );
        closed
            .milestones
            .retain(|milestone| milestone.id != "phase-1");
        let text = model::render("", &[pending("a.b", Tier::P0, "spike-f")]);
        assert_eq!(
            validate(&text, &closed).unwrap(),
            ["a.b: P0 row is pending on `spike-f`, later than `phase-1`"]
        );
    }

    #[test]
    fn measured_outcomes_need_a_test_id() {
        let fixture = fixture("measured");
        let mut matches = row("api.a", Tier::P2);
        matches.status.behaviour_matches = true;
        let mut verified = row("api.b", Tier::P3);
        verified.status.verified_on_platform = vec!["macos".to_owned()];
        assert_eq!(
            violations(&fixture, &[matches, verified]),
            [
                "api.a: claims a measured outcome without a test id",
                "api.b: claims a measured outcome without a test id"
            ]
        );
    }

    #[test]
    fn test_ids_must_resolve_to_a_function_or_a_trace() {
        let fixture = fixture("resolve");
        let mut row = row("api.a", Tier::P2);
        row.tests = [
            "test:lt-core::next_turns",
            "test:lt-core::other",
            "test:lt-core::mix",
            "test:lt-core::quoted",
            "test:lt-core::after_other",
            "test:lt-core::in_string",
            "test:lt-core::in_raw_string",
            "test:lt-core::nested",
            "test:lt-core::in_test_module",
            "test:lt-core::inner_test",
            "test:lt-core::leaf_test",
            "test:lt-core::by_path",
            "test:lt-core::placed_test",
            "test:lt-core::relocated_test",
            "test:lt-core::bin_test",
            "test:lt-core::integration",
            "test:lt-core::suite_test",
            "test:lt-core::odd_path",
            "test:lt-core::skipped",
            "test:lt-core::sometimes",
            "test:lt-core::windows_only",
            "test:lt-core::compiled_out",
            "test:lt-core::orphaned",
            "test:lt-core::missing",
            "test:lt-core::built_only",
            "test:lt-ui::x",
            "replay:absent",
            "replay:../odd-spread",
            "next_turns",
            "test:lt-core",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(
            violations(&fixture, &[row]),
            [
                "api.a: `test:lt-core::mix` does not resolve: no test `mix` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::quoted` does not resolve: no test `quoted` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::after_other` does not resolve: no test `after_other` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::in_string` does not resolve: no test `in_string` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::in_raw_string` does not resolve: no test `in_raw_string` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::skipped` does not resolve: no test `skipped` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::sometimes` does not resolve: no test `sometimes` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::windows_only` does not resolve: no test `windows_only` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::compiled_out` does not resolve: no test `compiled_out` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::orphaned` does not resolve: no test `orphaned` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::missing` does not resolve: no test `missing` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::built_only` does not resolve: no test `built_only` that every lane runs in `lt-core`",
                "api.a: `test:lt-ui::x` names `lt-ui`, which is not a workspace crate",
                "api.a: `replay:absent` does not resolve to oracle/traces/absent/trace.json",
                "api.a: `replay:../odd-spread` does not resolve to oracle/traces/../odd-spread/trace.json",
                "api.a: `next_turns` is neither `test:<crate>::<fn>` nor `replay:<trace>`",
                "api.a: `test:lt-core` is neither `test:<crate>::<fn>` nor `replay:<trace>`",
            ]
        );
    }

    #[test]
    fn a_crate_source_that_is_not_rust_fails_resolution_by_name() {
        let fixture = fixture("unparsable");
        fs::write(
            fixture
                .workspace
                .root
                .join("crates/lt-core/src/deep/inner.rs"),
            "fn {",
        )
        .unwrap();
        let mut row = row("api.a", Tier::P2);
        row.tests = vec!["test:lt-core::next_turns".to_owned()];
        let error = validate(&model::render("", &[row]), &fixture.workspace).unwrap_err();
        assert!(error.to_string().contains("inner.rs: "), "{error}");
    }

    #[test]
    fn a_declared_module_without_a_file_fails_resolution_by_name() {
        let fixture = fixture("dangling");
        fs::remove_file(
            fixture
                .workspace
                .root
                .join("crates/lt-core/src/deep/mod.rs"),
        )
        .unwrap();
        let mut row = row("api.a", Tier::P2);
        row.tests = vec!["test:lt-core::in_test_module".to_owned()];
        let error = validate(&model::render("", &[row]), &fixture.workspace).unwrap_err();
        assert!(error.to_string().contains("mod.rs: "), "{error}");
    }

    #[test]
    fn targets_follow_the_manifest_when_discovery_is_off() {
        let fixture = fixture("explicit");
        let root = &fixture.workspace.root;
        let core = root.join("crates/lt-core");
        fs::write(core.join("src/main.rs"), "#[test]\nfn main_test() {}\n").unwrap();
        let listed = |workspace: &Workspace| {
            workspace.crates["lt-core"]
                .targets
                .iter()
                .map(|target| {
                    target
                        .strip_prefix(&core)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/")
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            listed(&Workspace::load(root).unwrap()),
            [
                "checks/odd.rs",
                "src/bin/tool.rs",
                "src/lib.rs",
                "src/main.rs",
                "tests/it.rs",
                "tests/suite/main.rs",
            ]
        );

        fs::write(
            core.join("Cargo.toml"),
            "[package]\nname = \"lt-core\"\nautobins = false\nautotests = false\n\n[lib]\npath = \"src/deep/mod.rs\"\n\n[[bin]]\nname = \"tool\"\npath = \"src/bin/tool.rs\"\n",
        )
        .unwrap();
        let workspace = Workspace::load(root).unwrap();
        assert_eq!(
            listed(&workspace),
            ["src/bin/tool.rs", "src/deep/mod.rs", "src/lib.rs"]
        );
        let mut row = row("api.a", Tier::P2);
        row.tests = ["test:lt-core::bin_test", "test:lt-core::integration"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(
            validate(&model::render("", &[row]), &workspace).unwrap(),
            [
                "api.a: `test:lt-core::integration` does not resolve: no test `integration` that every lane runs in `lt-core`"
            ]
        );
    }

    #[test]
    fn identity_owner_and_platform_fields_are_checked() {
        let fixture = fixture("fields");
        let mut odd = row("nodot", Tier::P2);
        odd.owner = "nv-core".to_owned();
        odd.source = " ".to_owned();
        odd.expected = String::new();
        odd.platforms = vec!["x11".to_owned(), "x11".to_owned(), "beos".to_owned()];
        odd.status.verified_on_platform = vec!["macos".to_owned()];
        odd.tests = vec!["test:lt-core::next_turns".to_owned()];
        let mut empty = row("a.b", Tier::P2);
        empty.platforms.clear();
        let rows = [odd, empty, row("a.b", Tier::P3), row(".x", Tier::P3)];
        assert_eq!(
            violations(&fixture, &rows),
            [
                "nodot: id must be `<namespace>.<name>`",
                "nodot: `source` is empty",
                "nodot: `expected` is empty",
                "nodot: owner `nv-core` is not a workspace crate",
                "nodot: `platforms` repeats a lane",
                "nodot: `platforms` names unknown lane `beos`",
                "nodot: verified on `macos`, which is not in `platforms`",
                "a.b: `platforms` is empty",
                "a.b: duplicate id",
                ".x: id must be `<namespace>.<name>`",
            ]
        );
    }

    #[test]
    fn a_row_with_two_owners_or_a_missing_field_fails_the_schema() {
        let fixture = fixture("schema");
        let text = model::render("", &[row("a.b", Tier::P2)]);
        let two_owners = text.replace("owner = \"lt-core\"", "owner = [\"lt-core\", \"lt-ui\"]");
        let messages = validate(&two_owners, &fixture.workspace).unwrap();
        assert!(
            messages.len() == 1
                && messages[0].starts_with("schema: ")
                && messages[0].contains("expected a string"),
            "{messages:?}"
        );
        let no_status = text.split("[rows.status]").next().unwrap();
        assert!(
            validate(no_status, &fixture.workspace).unwrap()[0].contains("missing field `status`")
        );
    }
}
