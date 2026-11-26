//! Descriptor helpers. External bytes arrive as granted descriptors, never paths.

use std::fs::File;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use lt_format_api::transport::Channel;
use lt_format_api::wire::{WORKER_FD, WORKER_FD_ENV};
use lt_format_api::{Limit, ProviderError};

use crate::parse::FILE_CAP;

/// Connects the socket the supervisor placed on [`WORKER_FD`].
///
/// # Errors
///
/// [`ExitCode::FAILURE`] when the environment is missing or `PR_SET_DUMPABLE` fails.
pub fn connect() -> Result<Channel, ExitCode> {
    if std::env::var(WORKER_FD_ENV)
        .ok()
        .and_then(|value| value.parse::<i32>().ok())
        != Some(WORKER_FD)
    {
        eprintln!("{WORKER_FD_ENV} must be {WORKER_FD}; start this worker through lt-format-host");
        return Err(ExitCode::FAILURE);
    }
    // SAFETY: PR_SET_DUMPABLE takes an integer and touches no memory.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) } == -1 {
        eprintln!(
            "PR_SET_DUMPABLE failed: {}",
            std::io::Error::last_os_error()
        );
        return Err(ExitCode::FAILURE);
    }
    // SAFETY: the supervisor placed the connected socket on WORKER_FD and
    // announced it through WORKER_FD_ENV; nothing else owns that number.
    let stream = UnixStream::from(unsafe { OwnedFd::from_raw_fd(WORKER_FD) });
    Ok(Channel::new(stream))
}

/// Reads at most [`FILE_CAP`] bytes from a source descriptor.
///
/// # Errors
///
/// [`ProviderError::LimitExceeded`] past the cap and [`ProviderError::Truncated`]
/// when the descriptor ends before `len`.
pub fn read_source(file: &File, len: Option<u64>) -> Result<Vec<u8>, ProviderError> {
    let declared = len.unwrap_or(FILE_CAP as u64);
    if declared > FILE_CAP as u64 {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    let wanted = usize::try_from(declared).unwrap_or(FILE_CAP);
    let mut buf = vec![0_u8; wanted];
    let mut filled = 0;
    while filled < buf.len() {
        match file.read_at(&mut buf[filled..], filled as u64) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(ProviderError::Corrupt(format!("read: {error}"))),
        }
    }
    if len.is_some() && filled != wanted {
        return Err(ProviderError::Truncated);
    }
    buf.truncate(filled);
    Ok(buf)
}

/// Reads a granted descriptor, refusing anything over `cap`.
///
/// # Errors
///
/// [`ProviderError::LimitExceeded`] over `cap` and IO failures as corrupt input.
pub fn read_grant(fd: OwnedFd, cap: usize) -> Result<Vec<u8>, ProviderError> {
    let file = File::from(fd);
    let len = file
        .metadata()
        .map_err(|error| ProviderError::Corrupt(format!("grant: {error}")))?
        .len();
    if len > cap as u64 {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    let len = usize::try_from(len).unwrap_or(cap);
    let mut buf = vec![0_u8; len];
    file.read_exact_at(&mut buf, 0)
        .map_err(|_| ProviderError::Truncated)?;
    Ok(buf)
}
