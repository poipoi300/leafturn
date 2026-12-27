//! One side of a worker connection over a Unix stream socket, with
//! descriptors attached as `SCM_RIGHTS` to the first byte of a frame.
//!
//! Linux uses `MSG_NOSIGNAL` and `MSG_CMSG_CLOEXEC`. On macOS the host
//! configures both sockets before passing one to the worker.

use std::cell::Cell;
use std::io::{IoSlice, IoSliceMut};
use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};
use serde::{Serialize, de::DeserializeOwned};

use crate::wire::{HEADER_BYTES, WireError, decode, encode, payload_len};

/// Descriptors one frame may carry.
pub const MAX_FDS: usize = 2;

/// A framed, descriptor-capable connection.
#[derive(Debug)]
pub struct Channel {
    stream: UnixStream,
    // Frames must be exchanged by one caller at a time.
    _single_exchange: PhantomData<Cell<()>>,
    #[cfg(target_os = "macos")]
    receive_rights: bool,
}

impl Channel {
    /// Wraps a connected stream socket with no read or write timeout.
    /// On macOS the socket must already have `SO_NOSIGPIPE` set, as it does
    /// for the worker endpoint returned by `host_pair`.
    #[must_use]
    pub const fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            _single_exchange: PhantomData,
            #[cfg(target_os = "macos")]
            receive_rights: true,
        }
    }

    /// Creates both ends of a worker connection with per-socket SIGPIPE suppression.
    ///
    /// # Errors
    ///
    /// Socket creation or setup failed.
    #[cfg(target_os = "macos")]
    pub fn host_pair() -> std::io::Result<(Self, UnixStream)> {
        let (ours, theirs) = UnixStream::pair()?;
        rustix::net::sockopt::set_socket_nosigpipe(&ours, true)?;
        rustix::net::sockopt::set_socket_nosigpipe(&theirs, true)?;
        // Workers send no capabilities. A plain read discards ancillary
        // rights in the kernel, so no unmarked fd appears in the host.
        let host = Self {
            receive_rights: false,
            ..Self::new(ours)
        };
        Ok((host, theirs))
    }

    /// The underlying socket.
    #[must_use]
    pub const fn stream(&self) -> &UnixStream {
        &self.stream
    }

    /// Sends one frame with up to [`MAX_FDS`] descriptors.
    ///
    /// # Errors
    ///
    /// Encoding or socket failures.
    pub fn send<T: Serialize>(&self, message: &T, fds: &[BorrowedFd<'_>]) -> Result<(), WireError> {
        self.send_until(message, fds, None)
    }

    /// Sends one frame, including partial writes, by the exchange deadline.
    ///
    /// # Errors
    ///
    /// An expired deadline, encoding or socket failure.
    pub fn send_until<T: Serialize>(
        &self,
        message: &T,
        fds: &[BorrowedFd<'_>],
        deadline: Option<Instant>,
    ) -> Result<(), WireError> {
        if fds.len() > MAX_FDS {
            return Err(WireError::Descriptors("too many descriptors for one frame"));
        }
        let frame = encode(message)?;
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        if !fds.is_empty() && !control.push(SendAncillaryMessage::ScmRights(fds)) {
            return Err(WireError::Descriptors("control buffer too small"));
        }
        let mut sent = self.write(deadline, |flags| {
            rustix::net::sendmsg(&self.stream, &[IoSlice::new(&frame)], &mut control, flags)
        })?;
        while sent < frame.len() {
            sent += self.write(deadline, |flags| {
                rustix::net::send(&self.stream, &frame[sent..], flags)
            })?;
        }
        Ok(())
    }

    fn write(
        &self,
        deadline: Option<Instant>,
        mut send: impl FnMut(SendFlags) -> rustix::io::Result<usize>,
    ) -> Result<usize, WireError> {
        // A blocking send can wait for socket space multiple times in one
        // syscall. Keep the send nonblocking so only poll waits for capacity.
        let flags = if deadline.is_some() {
            SEND_FLAGS | SendFlags::DONTWAIT
        } else {
            SEND_FLAGS
        };
        // Darwin can block a Unix stream send despite MSG_DONTWAIT. Clones of
        // the stream share this flag, so none may be in use during the send.
        #[cfg(target_os = "macos")]
        let restore_blocking = deadline.is_some()
            && !rustix::fs::fcntl_getfl(&self.stream)
                .map_err(std::io::Error::from)?
                .contains(rustix::fs::OFlags::NONBLOCK);
        #[cfg(target_os = "macos")]
        if restore_blocking {
            self.stream.set_nonblocking(true)?;
        }
        let written = self.socket_io(deadline, PollFlags::OUT, || send(flags));
        #[cfg(target_os = "macos")]
        let restored = if restore_blocking {
            self.stream.set_nonblocking(false)
        } else {
            Ok(())
        };
        let bytes = written?;
        #[cfg(target_os = "macos")]
        restored?;
        if bytes == 0 {
            return Err(WireError::Closed);
        }
        Ok(bytes)
    }

    fn socket_io<T>(
        &self,
        deadline: Option<Instant>,
        interest: PollFlags,
        mut operation: impl FnMut() -> rustix::io::Result<T>,
    ) -> Result<T, WireError> {
        loop {
            remaining(deadline)?;
            match operation() {
                Ok(value) => {
                    remaining(deadline)?;
                    return Ok(value);
                }
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::AGAIN) if deadline.is_some() => {
                    let left = remaining(deadline)?.expect("poll only with a deadline");
                    let timeout = Timespec::try_from(left).map_err(std::io::Error::other)?;
                    let mut events = [PollFd::new(&self.stream, interest)];
                    match rustix::event::poll(&mut events, Some(&timeout)) {
                        Ok(0) => return Err(WireError::Timeout),
                        Ok(_) | Err(rustix::io::Errno::INTR) => {}
                        Err(error) => return Err(timeout_or_io(error.into())),
                    }
                }
                Err(error) => return Err(timeout_or_io(error.into())),
            }
        }
    }

    /// Receives one frame and any descriptors attached to it, waiting until
    /// `deadline` at the latest.
    ///
    /// # Errors
    ///
    /// [`WireError::Timeout`] after the deadline, [`WireError::Closed`] at
    /// end of stream, and protocol or socket failures.
    pub fn recv<T: DeserializeOwned>(
        &self,
        deadline: Option<Instant>,
    ) -> Result<(T, Vec<OwnedFd>), WireError> {
        let mut header = [0; HEADER_BYTES];
        let mut fds = Vec::new();
        let mut filled = 0;
        let flags = if deadline.is_some() {
            RecvFlags::DONTWAIT
        } else {
            RecvFlags::empty()
        };
        #[cfg(target_os = "macos")]
        if !self.receive_rights {
            self.read_exact(&mut header, flags, deadline)?;
            filled = HEADER_BYTES;
        }
        while filled < HEADER_BYTES {
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
            let mut control = RecvAncillaryBuffer::new(&mut space);
            let received = self.socket_io(deadline, PollFlags::IN, || {
                rustix::net::recvmsg(
                    &self.stream,
                    &mut [IoSliceMut::new(&mut header[filled..])],
                    &mut control,
                    RECV_FLAGS | flags,
                )
            })?;
            if received.flags.contains(rustix::net::ReturnFlags::CTRUNC) {
                return Err(WireError::Descriptors("control data truncated"));
            }
            for message in control.drain() {
                if let RecvAncillaryMessage::ScmRights(rights) = message {
                    for fd in rights {
                        #[cfg(target_os = "macos")]
                        rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC)
                            .map_err(std::io::Error::from)?;
                        fds.push(fd);
                    }
                }
            }
            if fds.len() > MAX_FDS {
                return Err(WireError::Descriptors("too many descriptors for one frame"));
            }
            if received.bytes == 0 {
                return Err(WireError::Closed);
            }
            filled += received.bytes;
        }
        let mut payload = vec![0; payload_len(header)?];
        self.read_exact(&mut payload, flags, deadline)?;
        let message = decode(&payload)?;
        remaining(deadline)?;
        Ok((message, fds))
    }

    fn read_exact(
        &self,
        mut bytes: &mut [u8],
        flags: RecvFlags,
        deadline: Option<Instant>,
    ) -> Result<(), WireError> {
        while !bytes.is_empty() {
            let (_, count) = self.socket_io(deadline, PollFlags::IN, || {
                rustix::net::recv(&self.stream, &mut *bytes, flags)
            })?;
            if count == 0 {
                return Err(WireError::Closed);
            }
            bytes = &mut bytes[count..];
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
const SEND_FLAGS: SendFlags = SendFlags::NOSIGNAL;
#[cfg(target_os = "linux")]
const RECV_FLAGS: RecvFlags = RecvFlags::CMSG_CLOEXEC;
#[cfg(target_os = "macos")]
const SEND_FLAGS: SendFlags = SendFlags::empty();
#[cfg(target_os = "macos")]
const RECV_FLAGS: RecvFlags = RecvFlags::empty();

fn remaining(deadline: Option<Instant>) -> Result<Option<Duration>, WireError> {
    deadline
        .map(|deadline| {
            deadline
                .checked_duration_since(Instant::now())
                .filter(|left| !left.is_zero())
                .ok_or(WireError::Timeout)
        })
        .transpose()
}

impl AsFd for Channel {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

fn timeout_or_io(error: std::io::Error) -> WireError {
    match error.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => WireError::Timeout,
        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe => WireError::Closed,
        _ => WireError::Io(error),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Seek, Write};
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    use super::*;
    use crate::wire::{HostMessage, PROTOCOL_VERSION};

    fn pair() -> (Channel, Channel) {
        let (a, b) = UnixStream::pair().unwrap();
        #[cfg(target_os = "macos")]
        for end in [&a, &b] {
            rustix::net::sockopt::set_socket_nosigpipe(end, true).unwrap();
        }
        (Channel::new(a), Channel::new(b))
    }

    #[test]
    fn descriptors_arrive_with_their_frame() {
        let (host, worker) = pair();
        let mut file = tempfile();
        file.write_all(b"shared").unwrap();
        host.send(
            &HostMessage::Open {
                session: 3,
                len: Some(6),
            },
            &[file.as_fd()],
        )
        .unwrap();
        host.send(&HostMessage::Close { session: 3 }, &[]).unwrap();
        let (open, fds) = worker.recv::<HostMessage>(None).unwrap();
        assert_eq!(
            open,
            HostMessage::Open {
                session: 3,
                len: Some(6)
            }
        );
        assert_eq!(fds.len(), 1);
        assert!(
            rustix::io::fcntl_getfd(&fds[0])
                .unwrap()
                .contains(rustix::io::FdFlags::CLOEXEC)
        );
        let mut received = std::fs::File::from(fds.into_iter().next().unwrap());
        received.rewind().unwrap();
        let mut text = String::new();
        received.read_to_string(&mut text).unwrap();
        assert_eq!(text, "shared");
        let (close, fds) = worker.recv::<HostMessage>(None).unwrap();
        assert_eq!(close, HostMessage::Close { session: 3 });
        assert!(fds.is_empty());
    }

    #[test]
    fn large_frames_cross_in_pieces() {
        let (host, worker) = pair();
        let head = vec![9; 3 << 20];
        let message = HostMessage::Probe {
            head,
            name_hint: None,
        };
        let sender = std::thread::spawn(move || host.send(&message, &[]).map(|()| message));
        let (received, _) = worker.recv::<HostMessage>(None).unwrap();
        assert_eq!(received, sender.join().unwrap().unwrap());
    }

    #[test]
    fn a_peer_that_stops_reading_times_out_the_writer() {
        let (host, _silent) = pair();
        rustix::net::sockopt::set_socket_send_buffer_size(&host, 4096).unwrap();
        let message = HostMessage::Probe {
            head: vec![0; 1 << 20],
            name_hint: None,
        };
        let deadline = Instant::now() + Duration::from_millis(50);
        assert!(matches!(
            host.send_until(&message, &[], Some(deadline)),
            Err(WireError::Timeout)
        ));
    }

    #[test]
    fn a_slow_reader_cannot_extend_the_write_deadline() {
        let (host, worker) = pair();
        rustix::net::sockopt::set_socket_send_buffer_size(&host, 4096).unwrap();
        let reader = std::thread::spawn(move || {
            let mut buf = [0; 4096];
            while worker.stream().read(&mut buf).unwrap() != 0 {
                std::thread::sleep(Duration::from_millis(25));
            }
        });
        let message = HostMessage::Probe {
            head: vec![0; 256 << 10],
            name_hint: None,
        };
        let start = Instant::now();
        let result = host.send_until(&message, &[], Some(start + Duration::from_millis(100)));
        let elapsed = start.elapsed();
        let after = rustix::fs::fcntl_getfl(&host).unwrap();
        drop(host);
        reader.join().unwrap();
        assert!(!after.contains(rustix::fs::OFlags::NONBLOCK));
        assert!(matches!(result, Err(WireError::Timeout)), "{result:?}");
        assert!(elapsed < Duration::from_millis(500), "{elapsed:?}");
    }

    #[test]
    fn completion_after_the_deadline_is_rejected() {
        let (host, _worker) = pair();
        let deadline = Instant::now() + Duration::from_millis(20);
        let result = host.socket_io(Some(deadline), PollFlags::IN, || {
            while let Some(left) = deadline.checked_duration_since(Instant::now()) {
                std::thread::sleep(left);
            }
            Ok(1)
        });
        assert!(matches!(result, Err(WireError::Timeout)));
    }

    #[test]
    fn a_silent_peer_times_out_and_a_closed_peer_is_reported() {
        let (host, worker) = pair();
        let deadline = Instant::now() + Duration::from_millis(20);
        assert!(matches!(
            worker.recv::<HostMessage>(Some(deadline)),
            Err(WireError::Timeout)
        ));
        let past = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .unwrap();
        assert!(matches!(
            worker.recv::<HostMessage>(Some(past)),
            Err(WireError::Timeout)
        ));
        drop(host);
        assert!(matches!(
            worker.recv::<HostMessage>(None),
            Err(WireError::Closed)
        ));
    }

    #[test]
    fn a_frame_cut_mid_payload_is_reported_closed() {
        let (a, b) = UnixStream::pair().unwrap();
        let frame = encode(&HostMessage::Probe {
            head: vec![1; 64],
            name_hint: None,
        })
        .unwrap();
        (&a).write_all(&frame[..20]).unwrap();
        drop(a);
        assert!(matches!(
            Channel::new(b).recv::<HostMessage>(None),
            Err(WireError::Closed)
        ));
    }

    #[test]
    fn interrupted_calls_are_retried_and_other_errors_mapped() {
        let mut calls = 0;
        let (host, _worker) = pair();
        let result = host.write(None, |_| {
            calls += 1;
            if calls < 3 {
                Err(rustix::io::Errno::INTR)
            } else {
                Ok(calls)
            }
        });
        assert_eq!(result.unwrap(), 3);
        assert!(matches!(
            host.write(None, |_| Err(rustix::io::Errno::AGAIN)),
            Err(WireError::Timeout)
        ));
        assert!(matches!(
            host.write(None, |_| Err(rustix::io::Errno::CONNRESET)),
            Err(WireError::Closed)
        ));
        assert!(matches!(
            host.write(None, |_| Err(rustix::io::Errno::BADF)),
            Err(WireError::Io(_))
        ));
    }

    #[test]
    fn signals_do_not_extend_a_receive_deadline() {
        extern "C" fn ignore(_: libc::c_int) {}
        // SAFETY: installs a no-op handler; SA_RESTART is what makes the
        // kernel's EINTR on a timed socket receive surprising.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = ignore as extern "C" fn(libc::c_int) as usize;
            action.sa_flags = libc::SA_RESTART;
            assert_eq!(
                libc::sigaction(libc::SIGUSR1, &raw const action, std::ptr::null_mut()),
                0
            );
        }
        let (_host, worker) = pair();
        let started = Instant::now();
        let receiver = std::thread::spawn(move || {
            worker
                .recv::<HostMessage>(Some(Instant::now() + Duration::from_millis(200)))
                .map(drop)
        });
        let thread = std::os::unix::thread::JoinHandleExt::as_pthread_t(&receiver);
        while !receiver.is_finished() && started.elapsed() < Duration::from_secs(2) {
            // SAFETY: the thread is alive until `is_finished`; a late signal
            // to an exiting thread is harmless with the handler installed.
            unsafe { libc::pthread_kill(thread, libc::SIGUSR1) };
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(matches!(receiver.join().unwrap(), Err(WireError::Timeout)));
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_wrong_version_is_refused() {
        let (a, b) = UnixStream::pair().unwrap();
        let mut frame = encode(&HostMessage::Close { session: 0 }).unwrap();
        frame[4..6].copy_from_slice(&(PROTOCOL_VERSION + 1).to_le_bytes());
        (&a).write_all(&frame).unwrap();
        assert!(matches!(
            Channel::new(b).recv::<HostMessage>(None),
            Err(WireError::Version(_))
        ));
    }

    #[test]
    fn too_many_descriptors_are_refused_before_sending() {
        let (host, _worker) = pair();
        let file = tempfile();
        let fds = [file.as_fd(), file.as_fd(), file.as_fd()];
        assert!(matches!(
            host.send(&HostMessage::Close { session: 0 }, &fds),
            Err(WireError::Descriptors(_))
        ));
        assert_eq!(host.as_fd().as_raw_fd(), host.stream().as_raw_fd());
    }

    fn tempfile() -> std::fs::File {
        tempfile::tempfile().unwrap()
    }
}
