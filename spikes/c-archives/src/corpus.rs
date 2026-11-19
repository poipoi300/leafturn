//! Checks `lt-core`'s natural comparers against the comparator corpus.
//!
//! Cases marked `source-derived` follow from reading NeeView's managed
//! algorithm and must hold. Cases marked `oracle-pending` depend on Windows
//! collation; their expected order is a prediction, and the count of cases
//! where the portable comparer disagrees is a measurement of how far the
//! approximation is from the prediction, not a failure.

use lt_core::natural::{compare_entry_paths, compare_natural};
use serde::Deserialize;
use serde_json::{Value, json};
use std::cmp::Ordering;

/// The checked-in corpus.
pub const CORPUS: &str = include_str!("../../../fixtures/natural-sort/corpus.json");

#[derive(Deserialize)]
struct File {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    id: String,
    comparator: String,
    subject: String,
    status: String,
    names: Vec<String>,
    order: Vec<Group>,
}

/// One position in the expected order: a name index, or names that compare equal.
#[derive(Deserialize)]
#[serde(untagged)]
enum Group {
    One(usize),
    Tied(Vec<usize>),
}

impl Group {
    fn members(&self) -> Vec<usize> {
        match self {
            Self::One(index) => vec![*index],
            Self::Tied(indices) => indices.clone(),
        }
    }
}

impl Case {
    fn compare(&self, a: usize, b: usize) -> Ordering {
        let (a, b) = (&self.names[a], &self.names[b]);
        match self.subject.as_str() {
            "entry-path" => compare_entry_paths(a, b),
            _ => compare_natural(a, b),
        }
    }

    /// Whether the comparer reproduces the expected order, ties included.
    fn holds(&self) -> bool {
        let groups: Vec<Vec<usize>> = self.order.iter().map(Group::members).collect();
        let tied_ok = groups.iter().all(|group| {
            group
                .iter()
                .all(|&b| self.compare(group[0], b) == Ordering::Equal)
        });
        let ordered_ok = groups.iter().enumerate().all(|(position, earlier)| {
            groups[position + 1..].iter().all(|later| {
                earlier
                    .iter()
                    .all(|&a| later.iter().all(|&b| self.compare(a, b) == Ordering::Less))
            })
        });
        tied_ok && ordered_ok
    }
}

/// Evaluates every case and summarises the result.
///
/// # Errors
///
/// A message if the corpus does not parse.
pub fn evaluate(corpus: &str) -> Result<Value, String> {
    let file: File = serde_json::from_str(corpus).map_err(|error| error.to_string())?;
    let mut derived = (0, 0, Vec::new());
    let mut pending = (0, 0, Vec::new());
    let mut native = (0, 0);
    for case in &file.cases {
        let holds = case.holds();
        if case.comparator == "native" {
            native.0 += 1;
            native.1 += usize::from(holds);
            continue;
        }
        let bucket = if case.status == "source-derived" {
            &mut derived
        } else {
            &mut pending
        };
        bucket.0 += 1;
        bucket.1 += usize::from(holds);
        if !holds {
            bucket.2.push(case.id.clone());
        }
    }
    Ok(json!({
        "cases": file.cases.len(),
        "natural_source_derived": {"total": derived.0, "hold": derived.1, "failing": derived.2},
        "natural_oracle_pending": {"total": pending.0, "agree_with_prediction": pending.1, "disagree": pending.2},
        "native_oracle_pending": {"total": native.0, "agree_with_prediction_using_natural": native.1},
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_source_derived_case_holds_for_the_portable_comparers() {
        let report = evaluate(CORPUS).unwrap();
        let derived = &report["natural_source_derived"];
        assert!(derived["total"].as_u64().unwrap() >= 30, "{report}");
        assert_eq!(derived["failing"], json!([]), "{report}");
        assert_eq!(derived["hold"], derived["total"]);
    }

    #[test]
    fn oracle_pending_cases_are_counted_not_asserted() {
        let report = evaluate(CORPUS).unwrap();
        let pending = &report["natural_oracle_pending"];
        let total = pending["total"].as_u64().unwrap();
        assert!(total >= 20);
        assert!(pending["agree_with_prediction"].as_u64().unwrap() <= total);
        assert_eq!(
            pending["disagree"].as_array().unwrap().len() as u64
                + pending["agree_with_prediction"].as_u64().unwrap(),
            total
        );
        assert!(report["native_oracle_pending"]["total"].as_u64().unwrap() >= 10);
    }

    #[test]
    fn a_wrong_expectation_is_reported_as_failing() {
        let corpus = r#"{"cases": [
            {"id": "wrong", "comparator": "natural", "subject": "name", "status": "source-derived",
             "names": ["10", "9"], "order": [0, 1]},
            {"id": "tied", "comparator": "natural", "subject": "name", "status": "source-derived",
             "names": ["a", "a"], "order": [[0, 1]]},
            {"id": "path", "comparator": "natural", "subject": "entry-path", "status": "source-derived",
             "names": ["d/2", "d/10"], "order": [0, 1]}
        ]}"#;
        let report = evaluate(corpus).unwrap();
        assert_eq!(
            report["natural_source_derived"]["failing"],
            json!(["wrong"])
        );
        assert_eq!(report["natural_source_derived"]["hold"], 2);
        assert!(evaluate("not json").is_err());
    }
}
