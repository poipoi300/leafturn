use lt_source::is_cancelled;
use std::error::Error;
use std::fmt;
use std::io;

/// Why a ZIP could not be read, in the categories PLAN §6.2 asks providers to separate.
#[derive(Debug)]
pub enum ZipError {
    /// The source failed for a reason other than ending early or being cancelled.
    Io(io::Error),
    /// The reader's cancel token fired.
    Cancelled,
    /// No end-of-central-directory record was found: not a ZIP.
    NotZip,
    /// The source ends inside a structure it announced.
    Truncated(&'static str),
    /// A structure contradicts itself or the source length.
    Corrupt(&'static str),
    /// A valid feature this reader does not provide.
    Unsupported(String),
    /// The member is encrypted.
    PasswordRequired,
    /// A configured limit stopped the work; the archive may still be fine.
    LimitExceeded(String),
}

impl fmt::Display for ZipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "io error: {error}"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::NotZip => f.write_str("no end-of-central-directory record: not a ZIP archive"),
            Self::Truncated(what) => write!(f, "truncated archive: {what}"),
            Self::Corrupt(what) => write!(f, "corrupt archive: {what}"),
            Self::Unsupported(what) => write!(f, "unsupported: {what}"),
            Self::PasswordRequired => f.write_str("member is encrypted"),
            Self::LimitExceeded(what) => write!(f, "limit exceeded: {what}"),
        }
    }
}

impl Error for ZipError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl ZipError {
    /// Classifies a source error met while reading `what`.
    pub(crate) fn from_io(error: io::Error, what: &'static str) -> Self {
        if is_cancelled(&error) {
            Self::Cancelled
        } else if error.kind() == io::ErrorKind::UnexpectedEof {
            Self::Truncated(what)
        } else {
            Self::Io(error)
        }
    }

    /// Recovers the ZIP error a [`crate::MemberReader`] wrapped in an `io::Error`.
    pub fn from_member_io(error: io::Error) -> Self {
        if is_cancelled(&error) {
            return Self::Cancelled;
        }
        match error.into_inner() {
            Some(inner) => match inner.downcast::<Self>() {
                Ok(zip) => *zip,
                Err(other) => Self::Io(io::Error::other(other)),
            },
            None => Self::Io(io::ErrorKind::Other.into()),
        }
    }
}

impl From<ZipError> for io::Error {
    fn from(error: ZipError) -> Self {
        match error {
            ZipError::Io(error) => error,
            other => Self::new(io::ErrorKind::InvalidData, other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_source::{ByteSource, CancelToken, CancellableSource};

    #[test]
    fn cancellation_and_truncation_are_told_apart_from_io_failures() {
        let token = CancelToken::new();
        token.cancel();
        let source = CancellableSource::new(Vec::<u8>::new(), token);
        let cancelled = source.read_at(0, &mut [0]).unwrap_err();
        assert!(matches!(
            ZipError::from_io(cancelled, "x"),
            ZipError::Cancelled
        ));
        let eof = io::Error::from(io::ErrorKind::UnexpectedEof);
        assert!(matches!(
            ZipError::from_io(eof, "x"),
            ZipError::Truncated("x")
        ));
        let other = io::Error::from(io::ErrorKind::PermissionDenied);
        assert!(matches!(ZipError::from_io(other, "x"), ZipError::Io(_)));
    }

    #[test]
    fn a_zip_error_survives_a_round_trip_through_io_error() {
        let wrapped: io::Error = ZipError::Corrupt("bad").into();
        assert_eq!(wrapped.kind(), io::ErrorKind::InvalidData);
        assert!(matches!(
            ZipError::from_member_io(wrapped),
            ZipError::Corrupt("bad")
        ));
        let plain = io::Error::from(io::ErrorKind::TimedOut);
        let back: io::Error = ZipError::Io(plain).into();
        assert_eq!(back.kind(), io::ErrorKind::TimedOut);
        assert!(matches!(
            ZipError::from_member_io(io::Error::other("foreign")),
            ZipError::Io(_)
        ));
        assert!(matches!(
            ZipError::from_member_io(io::ErrorKind::Other.into()),
            ZipError::Io(_)
        ));
    }

    #[test]
    fn every_error_has_a_message_and_only_io_has_a_source() {
        let errors = [
            ZipError::Io(io::ErrorKind::NotFound.into()),
            ZipError::Cancelled,
            ZipError::NotZip,
            ZipError::Truncated("directory"),
            ZipError::Corrupt("count"),
            ZipError::Unsupported("method 99".into()),
            ZipError::PasswordRequired,
            ZipError::LimitExceeded("entries".into()),
        ];
        for error in &errors {
            assert!(!error.to_string().is_empty());
        }
        assert!(errors[0].source().is_some());
        assert!(errors[1..].iter().all(|error| error.source().is_none()));
    }
}
