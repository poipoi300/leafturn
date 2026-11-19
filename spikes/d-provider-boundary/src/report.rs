//! A results file rewritten atomically after every scenario.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// Scenario results keyed by name, persisted as they arrive.
#[derive(Debug)]
pub struct Report {
    path: PathBuf,
    root: Map<String, Value>,
}

impl Report {
    /// Starts a report at `path` with `environment` recorded first.
    ///
    /// # Errors
    ///
    /// The first write failing.
    pub fn create(path: &Path, environment: Value) -> std::io::Result<Self> {
        let mut report = Self {
            path: path.to_path_buf(),
            root: Map::new(),
        };
        report.record("environment", environment)?;
        Ok(report)
    }

    /// Adds one scenario and rewrites the file through a temporary sibling,
    /// so a crash leaves the previous complete file in place.
    ///
    /// # Errors
    ///
    /// The write or rename failing.
    pub fn record(&mut self, scenario: &str, result: Value) -> std::io::Result<()> {
        self.root.insert(scenario.into(), result);
        let partial = self.path.with_extension("partial");
        let text = serde_json::to_string_pretty(&self.root).map_err(std::io::Error::other)?;
        std::fs::write(&partial, text + "\n")?;
        std::fs::rename(partial, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn every_record_leaves_a_complete_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("results.json");
        let mut report = Report::create(&path, json!({"cpu": "x"})).unwrap();
        report.record("tiles", json!([1, 2])).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            written,
            json!({"environment": {"cpu": "x"}, "tiles": [1, 2]})
        );
        assert!(!path.with_extension("partial").exists());
        assert!(Report::create(&dir.path().join("missing/x.json"), json!(null)).is_err());
    }
}
