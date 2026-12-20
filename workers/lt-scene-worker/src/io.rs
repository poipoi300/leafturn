//! Descriptor helpers. External bytes arrive as granted descriptors, never paths.

use std::fs::File;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use lt_format_api::stream::{StreamHost, StreamWorker};
use lt_format_api::transport::Channel;
use lt_format_api::wire::{Confinement, WORKER_FD, WORKER_FD_ENV, WireError};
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
    lt_codec_worker::keep_profile();
    Ok(Channel::new(stream))
}

/// Completes the scene stream's required confinement exchange after hello.
pub(crate) fn confine_stream(channel: &Channel) -> Result<(), WireError> {
    let (message, fds) = channel.recv::<StreamHost>(None)?;
    if !fds.is_empty() {
        return Err(WireError::Descriptors("confine takes no descriptor"));
    }
    if message != StreamHost::Confine {
        return Err(WireError::Protocol("expected confine before open"));
    }
    let report = confine()?;
    channel.send(&StreamWorker::Confined(report), &[])?;
    if !confinement_complete(report) {
        return Err(WireError::Protocol("scene worker could not confine itself"));
    }
    Ok(())
}

pub(crate) fn confine() -> Result<Confinement, WireError> {
    if !lt_codec_worker::single_threaded()? {
        return Err(WireError::Protocol(
            "scene worker must be single-threaded before confinement",
        ));
    }
    Ok(lt_codec_worker::confine().report)
}

pub(crate) fn confinement_complete(report: Confinement) -> bool {
    report.no_new_privs && report.seccomp && report.landlock_abi != 0
}

/// Reads the declared span, or through EOF for an unsized descriptor.
///
/// # Errors
///
/// [`ProviderError::LimitExceeded`] past [`FILE_CAP`] and [`ProviderError::Truncated`]
/// when the descriptor ends before the declared span.
pub fn read_source(file: &File, offset: u64, len: Option<u64>) -> Result<Vec<u8>, ProviderError> {
    let cap = FILE_CAP as u64;
    if len.is_some_and(|len| len > cap) {
        return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
    }
    let end = offset
        .checked_add(len.unwrap_or(cap + 1))
        .ok_or_else(|| ProviderError::Corrupt("scene source range overflows".into()))?;
    let read_error = |error: std::io::Error| {
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            ProviderError::Truncated
        } else {
            ProviderError::Corrupt(format!("read: {error}"))
        }
    };
    if let Some(len) = len {
        let mut buf = vec![0; usize::try_from(len).expect("checked against FILE_CAP")];
        file.read_exact_at(&mut buf, offset).map_err(read_error)?;
        return Ok(buf);
    }

    let mut out = Vec::new();
    let mut position = offset;
    let mut chunk = [0; 16 << 10];
    while position < end {
        let take = usize::try_from((end - position).min(chunk.len() as u64)).expect("fits a chunk");
        match file.read_at(&mut chunk[..take], position) {
            Ok(0) => return Ok(out),
            Ok(read) => {
                position += read as u64;
                if position - offset > cap {
                    return Err(ProviderError::LimitExceeded(Limit::ReadBytes));
                }
                out.extend_from_slice(&chunk[..read]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(read_error(error)),
        }
    }
    Err(ProviderError::LimitExceeded(Limit::ReadBytes))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_spans_and_unsized_sources_respect_the_byte_limit() {
        use std::io::Write;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"prefixscene").unwrap();
        assert_eq!(read_source(&file, 6, Some(5)).unwrap(), b"scene");
        assert_eq!(read_source(&file, 6, None).unwrap(), b"scene");
        assert_eq!(
            read_source(&file, 6, Some(6)),
            Err(ProviderError::Truncated)
        );
        assert_eq!(
            read_source(&file, 0, Some(FILE_CAP as u64 + 1)),
            Err(ProviderError::LimitExceeded(Limit::ReadBytes))
        );
        file.set_len(FILE_CAP as u64).unwrap();
        assert_eq!(read_source(&file, 0, None).unwrap().len(), FILE_CAP);
        file.set_len(FILE_CAP as u64 + 1).unwrap();
        assert_eq!(
            read_source(&file, 0, None),
            Err(ProviderError::LimitExceeded(Limit::ReadBytes))
        );
    }
}
