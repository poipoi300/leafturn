//! Native worker framing over a private, connected Windows named pipe.
//!
//! Frames have a one-byte attachment count followed by that many little-endian
//! 64-bit handle values in the receiving process, then the usual wire frame.
//! Only the host can send attachments. The worker never supplies a handle
//! value for the host to open or close.

use std::cell::Cell;
use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::Instant;

use serde::{Serialize, de::DeserializeOwned};
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_BROKEN_PIPE, ERROR_IO_INCOMPLETE,
    ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ,
    GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, INFINITE, TerminateProcess,
};

use crate::wire::{HEADER_BYTES, WireError, decode, encode, payload_len};
#[path = "transport_windows/arena.rs"]
mod arena;
pub use arena::{Arena, OutputArena};

const MAX_HANDLES: usize = 2;

/// The environment variable that identifies the inherited read-only bootstrap pipe.
pub const WORKER_BOOTSTRAP_ENV: &str = "LT_WORKER_BOOTSTRAP";

/// A framed connection with host-to-worker handle transfer.
#[derive(Debug)]
pub struct Channel {
    pipe: OwnedHandle,
    // A host endpoint owns a handle to the receiving process. The worker
    // endpoint accepts attachments instead of sending them.
    peer: Option<OwnedHandle>,
    event: OwnedHandle,
    // The overlapped event belongs to a single exchange at a time.
    _single_exchange: Cell<()>,
}

impl Channel {
    /// Creates and connects both endpoints before the worker is started.
    ///
    /// # Errors
    ///
    /// Randomness or pipe creation failed.
    pub fn pair() -> io::Result<(OwnedHandle, OwnedHandle)> {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(io::Error::other)?;
        let nonce = u128::from_le_bytes(nonce);
        let name: Vec<_> = format!(r"\\.\pipe\leafturn-worker-{nonce:032x}")
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: the name is terminated and there are no optional buffers.
        let server = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 << 10,
                64 << 10,
                0,
                null(),
            )
        };
        let server = own(server)?;
        // SAFETY: the name is terminated. Both endpoints are opened by the
        // host, and neither handle is initially inheritable.
        let client = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        let client = own(client)?;
        // The client opened the sole instance before this call. Windows
        // reports ERROR_PIPE_CONNECTED for this ordering.
        let connect = Self::with_peer(server, None)?;
        match connect.io(None, |overlapped| {
            // SAFETY: io keeps overlapped and the pipe alive until completion.
            unsafe { ConnectNamedPipe(connect.pipe.as_raw_handle(), overlapped) }
        }) {
            Ok(_) => {}
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_CONNECTED.cast_signed()) => {}
            Err(error) => return Err(error),
        }
        Ok((connect.pipe, client))
    }

    /// Wraps the host's overlapped pipe and handle to its worker process.
    /// The process handle must permit handle duplication and termination.
    /// The host requests termination at an I/O deadline before waiting for
    /// cancellation to release the in-flight buffer.
    ///
    /// # Errors
    ///
    /// The I/O event could not be allocated.
    pub fn host(pipe: OwnedHandle, peer: OwnedHandle) -> io::Result<Self> {
        Self::with_peer(pipe, Some(peer))
    }

    /// Wraps the worker endpoint supplied by its supervisor.
    ///
    /// # Safety
    ///
    /// The pipe must be connected to the trusted supervisor, whose attachment
    /// values are fresh handles it duplicated into this process.
    ///
    /// # Errors
    ///
    /// The I/O event could not be allocated.
    pub unsafe fn worker(pipe: OwnedHandle) -> io::Result<Self> {
        Self::with_peer(pipe, None)
    }

    fn with_peer(pipe: OwnedHandle, peer: Option<OwnedHandle>) -> io::Result<Self> {
        // SAFETY: unnamed, non-inheritable, initially unsignalled event.
        let event = own(unsafe { CreateEventW(null(), 1, 0, null()) })?;
        Ok(Self {
            pipe,
            peer,
            event,
            _single_exchange: Cell::new(()),
        })
    }

    /// Sends a frame, waiting for the peer to read it.
    ///
    /// # Errors
    ///
    /// Encoding, handle transfer or pipe failures.
    pub fn send<T: Serialize>(
        &self,
        message: &T,
        handles: &[BorrowedHandle<'_>],
    ) -> Result<(), WireError> {
        self.send_until(message, handles, None)
    }

    /// Sends a frame within the exchange deadline.
    ///
    /// # Errors
    ///
    /// An expired deadline, encoding, handle transfer or pipe failures.
    pub fn send_until<T: Serialize>(
        &self,
        message: &T,
        handles: &[BorrowedHandle<'_>],
        deadline: Option<Instant>,
    ) -> Result<(), WireError> {
        if handles.len() > MAX_HANDLES {
            return Err(WireError::Descriptors("too many handles for one frame"));
        }
        let frame = encode(message)?;
        let count = u8::try_from(handles.len()).expect("at most two handles");
        let mut prefix = [0; 1 + MAX_HANDLES * 8];
        prefix[0] = count;
        if !handles.is_empty() {
            let peer = self
                .peer
                .as_ref()
                .ok_or(WireError::Descriptors("worker cannot send handles"))?;
            let (handle_slots, _) = prefix[1..].as_chunks_mut::<8>();
            for (handle, bytes) in handles.iter().zip(handle_slots) {
                let mut remote = null_mut();
                // SAFETY: the source and destination process handles are live.
                // The result belongs to the worker, which adopts it when it
                // reads the frame. On write failure the supervisor kills the
                // worker and the kernel closes any unseen duplicates.
                let result = unsafe {
                    DuplicateHandle(
                        GetCurrentProcess(),
                        handle.as_raw_handle(),
                        peer.as_raw_handle(),
                        &raw mut remote,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS,
                    )
                };
                if result == 0 {
                    return Err(io::Error::last_os_error().into());
                }
                bytes.copy_from_slice(&(remote as usize as u64).to_le_bytes());
            }
        }
        self.write_all(&prefix[..1 + handles.len() * 8], deadline)?;
        self.write_all(&frame, deadline)
    }

    /// Receives a frame and any handles the host duplicated into this worker.
    ///
    /// # Errors
    ///
    /// An expired deadline, invalid frame or pipe failure.
    pub fn recv<T: DeserializeOwned>(
        &self,
        deadline: Option<Instant>,
    ) -> Result<(T, Vec<OwnedHandle>), WireError> {
        let mut count = [0];
        self.read_exact(&mut count, deadline)?;
        let count = usize::from(count[0]);
        if count > MAX_HANDLES || (count != 0 && self.peer.is_some()) {
            return Err(WireError::Descriptors("unexpected handle count"));
        }
        let mut handles = Vec::with_capacity(count);
        for _ in 0..count {
            let mut bytes = [0; 8];
            self.read_exact(&mut bytes, deadline)?;
            let value = usize::try_from(u64::from_le_bytes(bytes))
                .map_err(|_| WireError::Descriptors("invalid handle value"))?;
            if value == 0
                || value == usize::MAX
                || handles
                    .iter()
                    .any(|handle: &OwnedHandle| handle.as_raw_handle() as usize == value)
            {
                return Err(WireError::Descriptors("invalid handle value"));
            }
            // SAFETY: this branch runs only in the worker. Its pipe endpoint
            // is private to the supervisor, which sent fresh, owned handles.
            handles.push(unsafe { OwnedHandle::from_raw_handle(value as HANDLE) });
        }
        let mut header = [0; HEADER_BYTES];
        self.read_exact(&mut header, deadline)?;
        let mut payload = vec![0; payload_len(header)?];
        self.read_exact(&mut payload, deadline)?;
        let message = decode(&payload)?;
        if past(deadline) {
            return Err(WireError::Timeout);
        }
        Ok((message, handles))
    }

    fn write_all(&self, mut bytes: &[u8], deadline: Option<Instant>) -> Result<(), WireError> {
        while !bytes.is_empty() {
            let len = u32::try_from(bytes.len()).expect("wire frames fit in u32");
            let count = self
                .io(deadline, |overlapped| {
                    // SAFETY: io keeps the operation alive while bytes is borrowed.
                    unsafe {
                        WriteFile(
                            self.pipe.as_raw_handle(),
                            bytes.as_ptr(),
                            len,
                            null_mut(),
                            overlapped,
                        )
                    }
                })
                .map_err(wire_io)?;
            if count == 0 {
                return Err(WireError::Closed);
            }
            bytes = &bytes[count..];
        }
        Ok(())
    }

    fn read_exact(&self, mut bytes: &mut [u8], deadline: Option<Instant>) -> Result<(), WireError> {
        while !bytes.is_empty() {
            let len = u32::try_from(bytes.len()).expect("wire frames fit in u32");
            let count = self
                .io(deadline, |overlapped| {
                    // SAFETY: io keeps the operation alive while bytes is borrowed.
                    unsafe {
                        ReadFile(
                            self.pipe.as_raw_handle(),
                            bytes.as_mut_ptr(),
                            len,
                            null_mut(),
                            overlapped,
                        )
                    }
                })
                .map_err(wire_io)?;
            if count == 0 {
                return Err(WireError::Closed);
            }
            bytes = &mut bytes[count..];
        }
        Ok(())
    }

    fn io(
        &self,
        deadline: Option<Instant>,
        start: impl FnOnce(*mut OVERLAPPED) -> i32,
    ) -> io::Result<usize> {
        if past(deadline) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let mut request = OVERLAPPED {
            hEvent: self.event.as_raw_handle(),
            ..OVERLAPPED::default()
        };
        if start(&raw mut request) == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING.cast_signed()) {
                return Err(error);
            }
        }
        let pipe = self.pipe.as_raw_handle();
        let mut count = 0;
        // SAFETY: request, event, pipe and the I/O buffer remain valid until
        // the operation completes, including after a cancellation request.
        unsafe {
            loop {
                let millis = deadline.map_or(INFINITE, |at| {
                    let nanos = at.saturating_duration_since(Instant::now()).as_nanos();
                    u32::try_from(nanos.div_ceil(1_000_000))
                        .unwrap_or(INFINITE - 1)
                        .min(INFINITE - 1)
                });
                if GetOverlappedResultEx(pipe, &raw const request, &raw mut count, millis, 0) != 0 {
                    return if past(deadline) {
                        Err(io::ErrorKind::TimedOut.into())
                    } else {
                        Ok(count as usize)
                    };
                }
                let error = io::Error::last_os_error();
                let timed_out = matches!(
                    error.raw_os_error().map(i32::cast_unsigned),
                    Some(WAIT_TIMEOUT | ERROR_IO_INCOMPLETE)
                );
                // Windows can report a timeout before the monotonic deadline.
                if timed_out && deadline.is_some_and(|at| Instant::now() < at) {
                    continue;
                }
                if timed_out && let Some(peer) = &self.peer {
                    TerminateProcess(peer.as_raw_handle(), 1);
                }
                CancelIoEx(pipe, &raw const request);
                GetOverlappedResult(pipe, &raw const request, &raw mut count, 1);
                return if timed_out {
                    Err(io::ErrorKind::TimedOut.into())
                } else {
                    Err(error)
                };
            }
        }
    }
}

fn past(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|at| Instant::now() >= at)
}

fn own(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: all callers get a fresh handle from a Win32 creation API.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn wire_io(error: io::Error) -> WireError {
    if error.kind() == io::ErrorKind::TimedOut {
        return WireError::Timeout;
    }
    if matches!(
        error.raw_os_error().map(i32::cast_unsigned),
        Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED)
    ) {
        return WireError::Closed;
    }
    WireError::Io(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::HostMessage;
    use std::time::Duration;

    fn pair() -> (Channel, Channel) {
        let (host, worker) = Channel::pair().unwrap();
        let mut peer = null_mut();
        // SAFETY: the current process pseudo handle is valid for both sides
        // of DuplicateHandle. The result is a real, owned process handle.
        let duplicated = unsafe {
            let local = GetCurrentProcess();
            DuplicateHandle(
                local,
                local,
                local,
                &raw mut peer,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        assert_ne!(duplicated, 0);
        // SAFETY: these are the two private ends of a single in-process test.
        let worker = unsafe { Channel::worker(worker) }.unwrap();
        (Channel::host(host, own(peer).unwrap()).unwrap(), worker)
    }

    #[test]
    fn the_private_pipe_endpoints_are_non_inheritable() {
        use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};
        let (server, client) = Channel::pair().unwrap();
        for pipe in [server, client] {
            let mut flags = 0;
            // SAFETY: the pipe and output slot are live.
            let result = unsafe { GetHandleInformation(pipe.as_raw_handle(), &raw mut flags) };
            assert_ne!(result, 0);
            assert_eq!(flags & HANDLE_FLAG_INHERIT, 0);
        }
    }

    #[test]
    fn an_unnamed_section_is_shared_with_the_worker() {
        use std::os::windows::io::AsHandle;
        let (host, worker) = pair();
        let (section, view) = Arena::create(4096).unwrap();
        let frame = HostMessage::Close { session: 9 };
        host.send(&frame, &[section.as_handle()]).unwrap();
        let (received, mut handles) = worker.recv::<HostMessage>(None).unwrap();
        assert_eq!(received, frame);
        let remote = handles.pop().unwrap();
        assert!(handles.is_empty());
        // SAFETY: the test maps exactly one writable view.
        let mut remote_view = unsafe { OutputArena::map(remote.as_handle(), 4096) }.unwrap();
        remote_view.write(0, &[11, 22, 33]);
        let first = view.snapshot(0..3).unwrap();
        remote_view.write(0, &[44, 55, 66]);
        assert_eq!(first, [11, 22, 33]);
        assert_eq!(view.snapshot(0..3).unwrap(), [44, 55, 66]);
        assert!(matches!(
            worker.send(&frame, &[remote.as_handle()]),
            Err(WireError::Descriptors(_))
        ));
    }

    #[test]
    fn a_stalled_pipe_times_out_and_cancels_its_io() {
        let (host, worker) = Channel::pair().unwrap();
        // Neither test endpoint supervises a process. Exercise pipe
        // cancellation without terminating the test process itself.
        let host = Channel::with_peer(host, None).unwrap();
        let worker = Channel::with_peer(worker, None).unwrap();
        let deadline = || Some(Instant::now() + Duration::from_millis(100));
        assert!(matches!(
            worker.recv::<HostMessage>(deadline()),
            Err(WireError::Timeout)
        ));
        let frame = HostMessage::Close { session: 4 };
        host.send(&frame, &[]).unwrap();
        assert_eq!(worker.recv::<HostMessage>(deadline()).unwrap().0, frame);
        let big = HostMessage::Probe {
            head: vec![0; 1 << 20],
            name_hint: None,
        };
        assert!(matches!(
            host.send_until(&big, &[], deadline()),
            Err(WireError::Timeout)
        ));
    }

    #[test]
    fn the_host_does_not_adopt_worker_supplied_handles() {
        let (host, worker) = pair();
        worker.write_all(&[1], None).unwrap();
        assert!(matches!(
            host.recv::<HostMessage>(None),
            Err(WireError::Descriptors(_))
        ));
    }
}
