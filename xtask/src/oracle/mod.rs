//! Synthetic books and evidence for the NeeView reading oracle.

pub mod cases;
pub mod fixtures;
pub mod shot;
pub mod trace;

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::sha256;

/// An oracle operation failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file operation failed.
    #[error("{path}: {source}")]
    Io {
        /// File being read or written.
        path: PathBuf,
        /// Underlying error.
        source: io::Error,
    },
    /// A PNG operation failed.
    #[error(transparent)]
    Image(#[from] image::ImageError),
    /// A JSON operation failed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// The fixture revision could not be read.
    #[error("could not read the fixture generator revision in {0}")]
    Revision(PathBuf),
    /// A trace or its associated evidence is invalid.
    #[error("{0}")]
    Trace(String),
    /// A PNG did not yield an unambiguous observation.
    #[error("{0}")]
    Shot(String),
    /// The first observation that differed during replay or repeatability comparison.
    #[error("step {step}: {field} differs (expected {expected}, got {actual})")]
    Mismatch {
        /// One-based input position (or 0 for trace-level metadata/profile comparisons).
        step: usize,
        /// Field path, including array indices.
        field: String,
        /// Recorded value as JSON or `<missing>`.
        expected: String,
        /// Replayed or second-run value as JSON or `<missing>`.
        actual: String,
    },
}

/// Dispatch an `oracle-*` subcommand against `root`, writing summary output to `out`.
///
/// # Errors
///
/// Returns an error if arguments are invalid or the requested oracle check fails.
pub(crate) fn run(
    task: &str,
    rest: &[String],
    root: &Path,
    out: &mut dyn Write,
) -> Result<(), Error> {
    let words: Vec<&str> = rest.iter().map(String::as_str).collect();
    let line = match (task, words.as_slice()) {
        ("oracle-fixtures", []) | ("oracle-fixtures", [_]) => {
            let dest = root.join(words.first().copied().unwrap_or("fixtures/oracle"));
            fixtures::generate(&dest, &fixtures::revision(root)?)?;
            format!("wrote {}", dest.join("manifest.json").display())
        }
        ("oracle-verify-fixtures", [dir]) => {
            let dir = root.join(dir);
            let books = fixtures::verify(&dir)?;
            format!("verified {books} book(s) in {}", dir.display())
        }
        ("oracle-decode", [dir, manifest]) => {
            let dir = root.join(dir);
            let count = trace::decode_directory(&dir, &root.join(manifest))?;
            format!(
                "decoded {count} shot(s) to {}",
                dir.join("decoded.json").display()
            )
        }
        ("oracle-check", []) => {
            let report = cases::check_workspace(root)?;
            format!(
                "oracle catalog ok: {}/{} required cases authored ({} seeds, {} smoke), {}/{} captured traces, catalog sha256={}",
                report.authored_required,
                report.required_total,
                report.seed_cases,
                report.smoke_cases,
                report.captured_required,
                report.required_total,
                report.catalog_sha256
            )
        }
        ("oracle-compare", [dir_a, dir_b, manifest]) => {
            let steps = trace::compare_run_directories(
                &root.join(dir_a),
                &root.join(dir_b),
                &root.join(manifest),
            )?;
            format!("two-run repeatability ok ({steps} step(s) matched)")
        }
        _ => {
            return Err(Error::Trace(format!(
                "unknown or invalid arguments for `{task}`"
            )));
        }
    };
    writeln!(out, "{line}").map_err(at(Path::new("<output>")))
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_owned(),
        source,
    }
}
