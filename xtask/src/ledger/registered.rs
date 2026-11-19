//! The authoritative half of the test-ID rule: a Rust test a row cites must
//! be one the test harness registers. `validate` reads source, which cannot
//! see what an attribute macro does to a function; this reads what
//! `cargo nextest list --message-format json` printed on the lane it ran on.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::model::Ledger;

/// The part of nextest's test list the rule needs.
#[derive(Deserialize)]
struct Listing {
    #[serde(rename = "rust-suites")]
    suites: BTreeMap<String, Suite>,
}

/// One test binary.
#[derive(Deserialize)]
struct Suite {
    #[serde(rename = "package-name")]
    package: String,
    /// Tests by their path inside the binary, such as `module::tests::name`.
    testcases: BTreeMap<String, Case>,
}

#[derive(Deserialize)]
struct Case {
    ignored: bool,
    #[serde(rename = "filter-match")]
    filter: Filter,
}

#[derive(Deserialize)]
struct Filter {
    /// `matches` when a plain run executes the test.
    status: String,
}

/// A test list or ledger that cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum RegisteredError {
    /// Not the JSON `cargo nextest list --message-format json` prints.
    #[error("not a nextest test list: {0}")]
    Listing(#[from] serde_json::Error),
    /// The ledger does not parse; `ledger validate` says why.
    #[error("the ledger does not parse: {0}")]
    Ledger(String),
}

/// One line for every `test:<crate>::<fn>` ID in the ledger that `listing`
/// does not show as a test a plain run executes: a function of that name
/// in a test binary of that package, not ignored and not filtered out.
/// `replay:` IDs and malformed IDs are `validate`'s to judge.
pub fn unregistered(ledger_text: &str, listing: &str) -> Result<Vec<String>, RegisteredError> {
    let listing: Listing = serde_json::from_str(listing)?;
    let ledger: Ledger = toml::from_str(ledger_text)
        .map_err(|error| RegisteredError::Ledger(error.message().to_owned()))?;
    let mut missing = Vec::new();
    for row in &ledger.rows {
        for test in &row.tests {
            let Some((package, function)) = test
                .strip_prefix("test:")
                .and_then(|rest| rest.split_once("::"))
            else {
                continue;
            };
            let named: Vec<&Case> = listing
                .suites
                .values()
                .filter(|suite| suite.package == package)
                .flat_map(|suite| &suite.testcases)
                .filter(|(path, _)| path.rsplit("::").next() == Some(function))
                .map(|(_, case)| case)
                .collect();
            let runs = |case: &&Case| !case.ignored && case.filter.status == "matches";
            let fault = if named.is_empty() {
                "is not a test the harness registers"
            } else if !named.iter().any(runs) {
                "is registered but ignored or filtered out of a plain run"
            } else {
                continue;
            };
            missing.push(format!("{}: `{test}` {fault}", row.id));
        }
    }
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::model::{self, Tier, tests::row};

    const LISTING: &str = r#"{
        "rust-build-meta": {},
        "test-count": 5,
        "rust-suites": {
            "lt-core": { "package-name": "lt-core", "kind": "lib", "testcases": {
                "book_setting::tests::mixes_per_field": { "ignored": false, "filter-match": { "status": "matches" } },
                "tests::slow": { "ignored": true, "filter-match": { "status": "matches" } },
                "tests::elsewhere": { "ignored": false, "filter-match": { "status": "mismatch", "reason": "expression" } },
                "top_level": { "ignored": false, "filter-match": { "status": "matches" } }
            } },
            "lt-core::it": { "package-name": "lt-core", "kind": "test", "testcases": {
                "slow": { "ignored": false, "filter-match": { "status": "matches" } }
            } },
            "lt-ui": { "package-name": "lt-ui", "kind": "lib", "testcases": {
                "tests::only_in_ui": { "ignored": false, "filter-match": { "status": "matches" } }
            } }
        }
    }"#;

    fn ledger(tests: &[&str]) -> String {
        let mut cited = row("cmd.Next", Tier::P0);
        cited.tests = tests.iter().map(|&test| test.to_owned()).collect();
        model::render("", &[cited])
    }

    #[test]
    fn a_cited_test_must_be_one_the_harness_runs() {
        // `slow` is ignored in one binary and runs in another: it runs.
        let registered = ledger(&[
            "test:lt-core::mixes_per_field",
            "test:lt-core::top_level",
            "test:lt-core::slow",
            "replay:odd-spread",
            "not an id",
        ]);
        assert_eq!(unregistered(&registered, LISTING).unwrap(), [""; 0]);

        // A function a macro removed is in the source and not in the list.
        let absent = ledger(&[
            "test:lt-core::removed_by_a_macro",
            "test:lt-core::only_in_ui",
            "test:lt-core::elsewhere",
            "test:lt-app::top_level",
        ]);
        assert_eq!(
            unregistered(&absent, LISTING).unwrap(),
            [
                "cmd.Next: `test:lt-core::removed_by_a_macro` is not a test the harness registers",
                "cmd.Next: `test:lt-core::only_in_ui` is not a test the harness registers",
                "cmd.Next: `test:lt-core::elsewhere` is registered but ignored or filtered out of a plain run",
                "cmd.Next: `test:lt-app::top_level` is not a test the harness registers",
            ]
        );
    }

    #[test]
    fn an_ignored_test_is_not_evidence() {
        let listing = LISTING.replace(
            r#""slow": { "ignored": false"#,
            r#""slow": { "ignored": true"#,
        );
        assert_eq!(
            unregistered(&ledger(&["test:lt-core::slow"]), &listing).unwrap(),
            [
                "cmd.Next: `test:lt-core::slow` is registered but ignored or filtered out of a plain run"
            ]
        );
    }

    #[test]
    fn unreadable_inputs_are_errors() {
        let ledger = ledger(&[]);
        assert!(matches!(
            unregistered(&ledger, "{}"),
            Err(RegisteredError::Listing(_))
        ));
        let error = unregistered("rows = 7", LISTING).unwrap_err();
        assert!(
            error.to_string().starts_with("the ledger does not parse: "),
            "{error}"
        );
    }
}
