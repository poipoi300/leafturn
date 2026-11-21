//! Synthetic books and evidence for the NeeView reading oracle.

pub mod fixtures;

use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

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
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_owned(),
        source,
    }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
