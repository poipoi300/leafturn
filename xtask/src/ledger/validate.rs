//! The ledger rules that CI enforces on the checked-in file.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use syn::visit::{self, Visit};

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
}

#[derive(Deserialize)]
struct ManifestWorkspace {
    members: Vec<String>,
}

#[derive(Deserialize)]
struct ManifestPackage {
    name: String,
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
    /// Member crate directories by package name.
    pub crates: BTreeMap<String, PathBuf>,
    /// Roadmap milestones in roadmap order.
    pub milestones: Vec<Milestone>,
}

fn read(path: &Path) -> Result<String, WorkspaceError> {
    fs::read_to_string(path).map_err(|source| WorkspaceError::Io {
        path: path.display().to_string(),
        source,
    })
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
                    let io = |source| WorkspaceError::Io {
                        path: parent.display().to_string(),
                        source,
                    };
                    for entry in fs::read_dir(&parent).map_err(io)? {
                        let path = entry.map_err(io)?.path();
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
            let package = parse::<Manifest>(&path)?
                .package
                .ok_or_else(|| shape(&path, "package"))?;
            crates.insert(package.name, directory);
        }
        let forge: Forge = parse(&root.join("forge.project.toml"))?;
        Ok(Self {
            root: root.to_owned(),
            crates,
            milestones: forge.v1.milestones,
        })
    }

    /// Names of the test functions a member crate declares: every `fn` under
    /// a `#[test]` attribute in a `.rs` file of the crate, found by parsing
    /// the files, so a name in a comment or string is not a test.
    fn test_names(&self, name: &str) -> Result<Option<BTreeSet<String>>, WorkspaceError> {
        let Some(directory) = self.crates.get(name) else {
            return Ok(None);
        };
        let mut tests = TestNames::default();
        let mut pending = vec![directory.clone()];
        while let Some(current) = pending.pop() {
            let io = |source| WorkspaceError::Io {
                path: current.display().to_string(),
                source,
            };
            for entry in fs::read_dir(&current).map_err(io)? {
                let path = entry.map_err(io)?.path();
                if path.is_dir() && path.file_name().is_some_and(|name| name != "target") {
                    pending.push(path);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    let file =
                        syn::parse_file(&read(&path)?).map_err(|source| WorkspaceError::Rust {
                            path: path.display().to_string(),
                            source,
                        })?;
                    tests.visit_file(&file);
                }
            }
        }
        Ok(Some(tests.0))
    }
}

/// Collects the names of functions carrying a `test` attribute, at any
/// module depth. `#[test]` and attribute paths ending in `test` both count.
#[derive(Default)]
struct TestNames(BTreeSet<String>);

impl<'ast> Visit<'ast> for TestNames {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        let is_test = item.attrs.iter().any(|attribute| {
            attribute
                .path()
                .segments
                .last()
                .is_some_and(|segment| segment.ident == "test")
        });
        if is_test {
            self.0.insert(item.sig.ident.to_string());
        }
        visit::visit_item_fn(self, item);
    }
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
            "`{test}` does not resolve: no `#[test] fn {function}` in `{name}`"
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
        fs::write(
            root.join("crates/lt-core/Cargo.toml"),
            "[package]\nname = \"lt-core\"\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/lt-core/src/deep/mod.rs"),
            "#[test]\n#[ignore]\n// slow\nfn next_turns() {}\nfn mix() {}\n// #[test]\n// fn quoted() {}\n#[test]\nfn other() {}\nfn after_other() {}\nconst S: &str = \"fn in_string() {}\";\nconst R: &str = r#\"\n#[test]\nfn in_raw_string() {}\n\"#;\nmod tests {\n    #[tokio::test]\n    async fn nested() {}\n}\n",
        )
        .unwrap();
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
                "api.a: `test:lt-core::mix` does not resolve: no `#[test] fn mix` in `lt-core`",
                "api.a: `test:lt-core::quoted` does not resolve: no `#[test] fn quoted` in `lt-core`",
                "api.a: `test:lt-core::after_other` does not resolve: no `#[test] fn after_other` in `lt-core`",
                "api.a: `test:lt-core::in_string` does not resolve: no `#[test] fn in_string` in `lt-core`",
                "api.a: `test:lt-core::in_raw_string` does not resolve: no `#[test] fn in_raw_string` in `lt-core`",
                "api.a: `test:lt-core::missing` does not resolve: no `#[test] fn missing` in `lt-core`",
                "api.a: `test:lt-core::built_only` does not resolve: no `#[test] fn built_only` in `lt-core`",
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
            fixture.workspace.root.join("crates/lt-core/src/broken.rs"),
            "fn {",
        )
        .unwrap();
        let mut row = row("api.a", Tier::P2);
        row.tests = vec!["test:lt-core::next_turns".to_owned()];
        let error = validate(&model::render("", &[row]), &fixture.workspace).unwrap_err();
        assert!(error.to_string().contains("broken.rs: "), "{error}");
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
