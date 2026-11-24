//! Why a book could not be opened, in terms a reader can act on.
//!
//! Every failure here is recoverable: the window that asked keeps working,
//! shows the message, and can open another book or try again. Nothing is left
//! half open.

use std::{
    io,
    path::{Path, PathBuf},
};

/// A failed attempt to open a book.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    /// The path is not a folder, a supported image or a supported archive.
    #[error(
        "Cannot open {}: it is not a folder, a supported image or an archive Leafturn reads. Choose another book to continue.",
        .path.display()
    )]
    Unsupported {
        /// What was asked for.
        path: PathBuf,
    },
    /// The path does not exist, or no longer does.
    #[error("Cannot open {}: it does not exist any more. Choose another book to continue.", .path.display())]
    Missing {
        /// What was asked for.
        path: PathBuf,
    },
    /// The system refused to read the path.
    #[error("Cannot open {}: the system refused access to it. Choose another book to continue.", .path.display())]
    Denied {
        /// What was asked for.
        path: PathBuf,
    },
    /// Access that the user granted to a folder has been withdrawn.
    #[error(
        "Access to {} was revoked, so its other pictures cannot be read. Open the picture again to grant the folder.",
        .directory.display()
    )]
    GrantRevoked {
        /// The folder whose grant is gone.
        directory: PathBuf,
    },
    /// The system's folder picker failed.
    #[error("Cannot ask for folder access: {message}. Choose another book to continue.")]
    Portal {
        /// What the portal said.
        message: String,
    },
    /// The folder the user granted does not hold the picture.
    #[error(
        "The folder {} does not contain {}. Open the picture again and choose its own folder.",
        .granted.display(),
        .path.display()
    )]
    WrongFolder {
        /// What the user chose.
        granted: PathBuf,
        /// The picture that was being opened.
        path: PathBuf,
    },
    /// Reading failed for another reason.
    #[error("Cannot open {}: {message}. Choose another book to continue.", .path.display())]
    Unreadable {
        /// What was asked for.
        path: PathBuf,
        /// What the system said.
        message: String,
    },
}

impl OpenError {
    /// The failure for `path` that the system reported as `error`.
    pub fn from_io(path: &Path, error: &io::Error) -> Self {
        let path = path.to_path_buf();
        match error.kind() {
            io::ErrorKind::NotFound => Self::Missing { path },
            io::ErrorKind::PermissionDenied => Self::Denied { path },
            _ => Self::Unreadable {
                path,
                message: error.to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_answer_picks_the_failure_and_each_message_names_the_way_on() {
        let path = Path::new("/books/a.cbz");
        assert!(matches!(
            OpenError::from_io(path, &io::Error::from(io::ErrorKind::NotFound)),
            OpenError::Missing { .. }
        ));
        assert!(matches!(
            OpenError::from_io(path, &io::Error::from(io::ErrorKind::PermissionDenied)),
            OpenError::Denied { .. }
        ));
        let other = OpenError::from_io(path, &io::Error::other("disk on fire"));
        assert!(other.to_string().contains("disk on fire"));
        for error in [
            OpenError::Unsupported { path: path.into() },
            OpenError::Missing { path: path.into() },
            OpenError::Denied { path: path.into() },
            other,
        ] {
            let text = error.to_string();
            assert!(text.contains("a.cbz") && text.contains("Choose another book"));
        }
    }
}
