//! The fourteen `cfg` rows that #36 names are settled against the reading MVP
//! boundary, and the rest of P0 claims no entry point that does not exist yet.
//! These tests read only committed files, so they run without `ref/`.

use std::fs;
use std::path::{Path, PathBuf};

use xtask::ledger::generate::LEDGER_PATH;
use xtask::ledger::model::{Ledger, Row, Tier};
use xtask::ledger::seed::UPSTREAM_ROUND_TRIP;
use xtask::ledger::validate::Workspace;

const COMPAT_TEST: &str =
    "test:lt-settings::reader_defaults_and_legacy_fields_keep_distinct_persistence_contracts";

const DECODE_TEST: &str =
    "test:lt-format-host::baseline_stills_open_with_bounded_correct_orientation_and_aspect";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask sits in the workspace root")
        .to_owned()
}

fn ledger() -> Ledger {
    let path = root().join(LEDGER_PATH);
    toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap()
}

/// One reviewed disposition: where the row ends up and what its text must say.
struct Disposition {
    id: &'static str,
    tier: Tier,
    /// The milestone a row without tests waits for.
    pending: Option<&'static str>,
    /// Whether the persistence-contract test is credited to the row.
    credited: bool,
    /// Whether the row's entry point accepts the input its tests give it.
    accepted: bool,
    /// Whether a test demonstrates the row's whole expectation.
    matches: bool,
    /// What the expectation must name: the milestone, the issue or the successor.
    names: &'static [&'static str],
}

const fn row(
    id: &'static str,
    tier: Tier,
    pending: Option<&'static str>,
    credited: bool,
    accepted: bool,
    matches: bool,
    names: &'static [&'static str],
) -> Disposition {
    Disposition {
        id,
        tier,
        pending,
        credited,
        accepted,
        matches,
        names,
    }
}

const DISPOSITIONS: [Disposition; 16] = [
    // Kept in the reading MVP, each with its Phase 1 persistence contract tested.
    row(
        "cfg.Archive.Zip.IsFileWriteAccessEnabled",
        Tier::P0,
        None,
        true,
        false,
        true,
        &["`false`", "archive.ZipArchive.WriteAccess"],
    ),
    row(
        "mode.PageContent.AnimatedStill",
        Tier::P0,
        None,
        true,
        true,
        true,
        &["first frame"],
    ),
    row(
        "cfg.View.IsLimitMove",
        Tier::P0,
        None,
        true,
        false,
        true,
        &["MovementConstraint"],
    ),
    row(
        "cfg.View.IsMoveLockStart",
        Tier::P0,
        None,
        true,
        false,
        true,
        &["MovementConstraint"],
    ),
    // Phase 2: animation, solid archives and the importer's converters.
    row(
        "cfg.Image.Standard.IsAnimatedGifEnabled",
        Tier::P1,
        Some("phase-2"),
        false,
        false,
        false,
        &["Phase 2", "AnimatedStill"],
    ),
    row(
        "cfg.Image.Standard.IsAnimatedPngEnabled",
        Tier::P1,
        Some("phase-2"),
        false,
        false,
        false,
        &["Phase 2", "AnimatedStill"],
    ),
    row(
        "cfg.Image.Standard.IsAnimatedWebpEnabled",
        Tier::P1,
        Some("phase-2"),
        false,
        false,
        false,
        &["Phase 2", "AnimatedStill"],
    ),
    row(
        "cfg.Performance.PreExtractSolidSize",
        Tier::P1,
        Some("phase-2"),
        false,
        false,
        false,
        &["7z and RAR", "Phase 2"],
    ),
    row(
        "cfg.Image.Standard.SupportFileTypes",
        Tier::P1,
        Some("phase-2"),
        false,
        false,
        false,
        &["#6", "SupportFileTypesAdd"],
    ),
    row(
        "cfg.View.ViewOrigin",
        Tier::P1,
        Some("phase-2"),
        false,
        false,
        false,
        &["#6", "ViewHorizontalOrigin"],
    ),
    row(
        "cfg.View.IsViewStartPositionCenter",
        Tier::P1,
        Some("phase-2"),
        false,
        false,
        false,
        &["#6", "ViewHorizontalOrigin"],
    ),
    row(
        "cfg.View.MainViewMergin",
        Tier::P1,
        Some("phase-2"),
        false,
        false,
        false,
        &["#6", "MainViewMargin"],
    ),
    // Phase 3: writing to a ZIP.
    row(
        "archive.ZipArchive.WriteAccess",
        Tier::P2,
        Some("phase-3"),
        false,
        false,
        false,
        &["PLAN §4.5"],
    ),
    // Declined: script-only aliases and a retired no-op, with the script runtime in #9.
    row(
        "cfg.Performance.IsPreExtractToMemory",
        Tier::P3,
        None,
        true,
        false,
        false,
        &["#9"],
    ),
    row(
        "cfg.View.AutoRotate",
        Tier::P3,
        None,
        true,
        false,
        false,
        &["#9", "cfg.BookSetting"],
    ),
    row(
        "cfg.View.BaseScale",
        Tier::P3,
        None,
        true,
        false,
        false,
        &["#9", "cfg.BookSetting"],
    ),
];

fn find<'a>(ledger: &'a Ledger, id: &str) -> &'a Row {
    ledger
        .rows
        .iter()
        .find(|row| row.id == id)
        .unwrap_or_else(|| panic!("the ledger has no row `{id}`"))
}

#[test]
fn reading_mvp_scope_dispositions_are_explicit() {
    let ledger = ledger();
    let workspace = Workspace::load(&root()).unwrap();
    for disposition in &DISPOSITIONS {
        let row = find(&ledger, disposition.id);
        let id = disposition.id;
        assert_eq!(row.tier, disposition.tier, "{id}");
        assert_eq!(row.status.pending.as_deref(), disposition.pending, "{id}");
        assert_eq!(
            row.tests.iter().any(|test| test == COMPAT_TEST),
            disposition.credited,
            "{id}: the persistence-contract test is credited to the rows it demonstrates and no others"
        );
        assert_eq!(row.status.behaviour_matches, disposition.matches, "{id}");
        assert_eq!(row.status.input_accepted, disposition.accepted, "{id}");
        assert!(
            row.status.verified_on_platform.is_empty(),
            "{id}: no lane is claimed without a trace"
        );
        for name in disposition.names {
            assert!(
                row.expected.contains(name),
                "{id} must name {name}: {}",
                row.expected
            );
        }
        // A row that waits names a milestone that exists and is not done.
        if let Some(milestone) = &row.status.pending {
            assert!(
                row.tests.is_empty(),
                "{id}: tests and pending exclude each other"
            );
            let found = workspace.milestones.iter().find(|m| &m.id == milestone);
            assert!(
                found.is_some_and(|m| !m.done),
                "{id}: pending on `{milestone}`"
            );
        }
    }
    let still = find(&ledger, "mode.PageContent.AnimatedStill");
    assert!(
        still.tests.iter().any(|test| test == DECODE_TEST),
        "{:?}",
        still.tests
    );
    // Every named row is settled, and the persistence-contract test is credited
    // to nothing else.
    let credited: Vec<&str> = ledger
        .rows
        .iter()
        .filter(|row| row.tests.iter().any(|test| test == COMPAT_TEST))
        .map(|row| row.id.as_str())
        .collect();
    let expected: Vec<&str> = ledger
        .rows
        .iter()
        .filter(|row| DISPOSITIONS.iter().any(|d| d.credited && d.id == row.id))
        .map(|row| row.id.as_str())
        .collect();
    assert_eq!(credited, expected);
}

#[test]
fn the_write_default_and_the_retired_view_keys_keep_their_upstream_facts() {
    let ledger = ledger();
    let write = find(&ledger, "cfg.Archive.Zip.IsFileWriteAccessEnabled");
    assert_eq!(write.defaults["default"].as_bool(), Some(false));
    assert_eq!(write.owner, "lt-settings");
    let origin = find(&ledger, "cfg.View.ViewOrigin");
    assert_eq!(
        origin.defaults["alternative"].as_str(),
        Some("ViewHorizontalOrigin, ViewVerticalOrigin"),
        "the generator resolves `nameof` holes of an interpolated alternative"
    );
    assert_eq!(
        find(&ledger, "cfg.View.AutoRotate").defaults["alternative"].as_str(),
        Some("nv.Config.BookSetting.AutoRotate")
    );
    // Upstream discards these two, so nothing is left for a converter.
    for id in ["cfg.View.IsLimitMove", "cfg.View.IsMoveLockStart"] {
        let row = find(&ledger, id);
        assert_eq!(row.defaults["json"].as_str(), Some("read"), "{id}");
        assert_eq!(
            row.defaults["alternative"].as_str(),
            Some("MovementConstraint"),
            "{id}"
        );
    }
    assert_eq!(
        find(&ledger, "cfg.Performance.IsPreExtractToMemory").defaults["json"].as_str(),
        Some("none")
    );
}

#[test]
fn a_reading_mvp_row_claims_no_entry_point_that_ships_later() {
    for row in ledger().rows.iter().filter(|row| row.tier == Tier::P0) {
        assert!(
            !row.expected.contains(UPSTREAM_ROUND_TRIP),
            "{} is P0 but still claims the UserSetting.json and `nv.Config` round trip: {}",
            row.id,
            row.expected
        );
        let claims_import_or_script =
            row.expected.contains("nv.Config") || row.expected.contains("UserSetting.json import");
        if claims_import_or_script && row.id.starts_with("cfg.") {
            assert!(
                row.expected.contains("#6")
                    || row.expected.contains("#9")
                    || row.expected.contains("not serialised"),
                "{} names the import or the script map without the issue that decides it",
                row.id
            );
        }
    }
}
