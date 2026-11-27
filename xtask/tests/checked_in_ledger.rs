//! The checked-in ledger, seed and importer schema satisfy their contracts.
//! These tests read only committed files, so they run without `ref/`.

use std::fs;
use std::path::{Path, PathBuf};

use xtask::ledger::generate::{LEDGER_PATH, SCHEMA_PATH, SEED_PATH};
use xtask::ledger::model::{Ledger, Tier};
use xtask::ledger::seed::Seed;
use xtask::ledger::validate::{Workspace, validate};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask sits in the workspace root")
        .to_owned()
}

fn read(relative: &str) -> String {
    fs::read_to_string(root().join(relative)).unwrap_or_else(|error| panic!("{relative}: {error}"))
}

#[test]
fn checked_in_ledger_satisfies_the_ledger_rules() {
    let workspace = Workspace::load(&root()).unwrap();
    let violations = validate(&read(LEDGER_PATH), &workspace).unwrap();
    assert!(
        violations.is_empty(),
        "{} violation(s):\n{}",
        violations.len(),
        violations.join("\n")
    );
}

#[test]
fn checked_in_ledger_covers_every_namespace_and_bounds_untested_reading_rows() {
    let ledger: Ledger = toml::from_str(&read(LEDGER_PATH)).unwrap();
    for namespace in [
        "cmd",
        "cmdalias",
        "cmdpreset",
        "cfg",
        "mode",
        "archive",
        "effect",
        "panel",
        "drag",
        "api",
        "susie",
        "file",
        "cli",
    ] {
        let prefix = format!("{namespace}.");
        assert!(
            ledger.rows.iter().any(|row| row.id.starts_with(&prefix)),
            "no `{namespace}` rows"
        );
    }
    for row in ledger
        .rows
        .iter()
        .filter(|row| matches!(row.tier, Tier::P0 | Tier::P1))
    {
        assert_ne!(
            row.tests.is_empty(),
            row.status.pending.is_none(),
            "{} needs tests or pending, not both",
            row.id
        );
    }
    let next = ledger
        .rows
        .iter()
        .find(|row| row.id == "cmd.NextPage")
        .expect("cmd.NextPage");
    assert_eq!(next.defaults["shortcut"].as_str(), Some("Left,LeftClick"));
    assert_eq!(next.defaults["touch"].as_str(), Some("TouchL1,TouchL2"));
    assert_eq!(next.defaults["mouse_gesture"].as_str(), Some("L"));
}

#[test]
fn seed_parses_and_every_evidence_rule_selects_rows_by_id() {
    let seed = Seed::parse(&read(SEED_PATH)).unwrap();
    for rule in &seed.rules {
        let evidence = rule.tests.is_some()
            || rule.behaviour_matches.is_some()
            || rule.verified_on_platform.is_some()
            || rule.pending.is_some();
        assert!(
            !evidence || rule.ids.is_some(),
            "evidence must name its rows: {rule:?}"
        );
    }
    let ledger: Ledger = toml::from_str(&read(LEDGER_PATH)).unwrap();
    for id in seed
        .rules
        .iter()
        .filter_map(|rule| rule.ids.as_ref())
        .flatten()
    {
        assert!(
            ledger.rows.iter().any(|row| &row.id == id),
            "seed names `{id}`, which the ledger lacks: regenerate"
        );
    }
}

#[test]
fn importer_schema_has_the_contracted_sections() {
    let schema: serde_json::Value = serde_json::from_str(&read(SCHEMA_PATH)).unwrap();
    assert_eq!(schema["source"]["version"], "46.3");
    for (section, array) in [
        ("enums", false),
        ("config", true),
        ("commands", true),
        ("parameters", false),
        ("input_schemes", false),
        ("command_aliases", true),
        ("drag_actions", true),
        ("drag_parameters", false),
    ] {
        assert_eq!(schema[section].is_array(), array, "{section}");
        assert_eq!(schema[section].is_object(), !array, "{section}");
    }
    let drag_parameters = schema["drag_parameters"].as_object().unwrap();
    for (key, class) in [
        ("MoveScale", "MoveScaleDragActionParameter"),
        ("Move", "MoveDragActionParameter"),
        ("Sensitive", "SensitiveDragActionParameter"),
    ] {
        assert_eq!(drag_parameters[key]["class"], class, "{key}");
        assert!(
            drag_parameters[key]["properties"]
                .as_array()
                .is_some_and(|props| !props.is_empty()),
            "{key}"
        );
    }
    let commands = schema["commands"].as_array().unwrap();
    for command in commands {
        let parameter = &command["parameter"];
        assert!(
            parameter.is_null() || schema["parameters"][parameter.as_str().unwrap()].is_object(),
            "{command}"
        );
        for partner in [&command["pair_partner"], &command["share"]] {
            assert!(
                partner.is_null() || commands.iter().any(|other| &other["name"] == partner),
                "{command}"
            );
        }
    }
    for property in schema["config"].as_array().unwrap() {
        let enumeration = &property["enum"];
        assert_eq!(
            property["kind"] == "enum",
            enumeration.is_string(),
            "{property}"
        );
        assert!(
            enumeration.is_null() || schema["enums"][enumeration.as_str().unwrap()].is_array(),
            "{property}"
        );
    }
}
