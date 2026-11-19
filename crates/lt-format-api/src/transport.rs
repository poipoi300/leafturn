//! One side of a worker connection over a Unix stream socket, with
//! descriptors attached as `SCM_RIGHTS` to the first byte of a frame.
//!
//! Linux only, like the worker executor: macOS needs `SO_NOSIGPIPE` in place
//! of `MSG_NOSIGNAL` and an explicit close-on-exec after `recvmsg`.

use std::cell::Cell;
use std::io::{IoSlice, IoSliceMut, Read};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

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
    /// The receive timeout the socket currently has, so a peer that never
    /// sets deadlines (a confined worker) never calls `setsockopt`.
    armed: Cell<Option<Duration>>,
}

impl Channel {
    /// Wraps a connected stream socket that has no receive timeout.
    #[must_use]
    pub const fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            armed: Cell::new(None),
        }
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
        if fds.len() > MAX_FDS {
            return Err(WireError::Descriptors("too many descriptors for one frame"));
        }
        let frame = encode(message)?;
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        if !fds.is_empty() && !control.push(SendAncillaryMessage::ScmRights(fds)) {
            return Err(WireError::Descriptors("control buffer too small"));
        }
        let mut sent = retry(|| {
            rustix::net::sendmsg(
                &self.stream,
                &[IoSlice::new(&frame)],
                &mut control,
                SendFlags::NOSIGNAL,
            )
        })?;
        while sent < frame.len() {
            sent += retry(|| rustix::net::send(&self.stream, &frame[sent..], SendFlags::NOSIGNAL))?;
        }
        Ok(())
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
        while filled < HEADER_BYTES {
            self.arm(deadline)?;
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MAX_FDS))];
            let mut control = RecvAncillaryBuffer::new(&mut space);
            // An interrupted receive goes back through `arm`, so the
            // remaining time shrinks instead of restarting with each signal.
            let received = match rustix::net::recvmsg(
                &self.stream,
                &mut [IoSliceMut::new(&mut header[filled..])],
                &mut control,
                RecvFlags::CMSG_CLOEXEC,
            ) {
                Err(rustix::io::Errno::INTR) => continue,
                other => other.map_err(|error| timeout_or_io(error.into()))?,
            };
            if received.flags.contains(rustix::net::ReturnFlags::CTRUNC) {
                return Err(WireError::Descriptors("control data truncated"));
            }
            for message in control.drain() {
                if let RecvAncillaryMessage::ScmRights(rights) = message {
                    fds.extend(rights);
                }
            }
            if received.bytes == 0 {
                return Err(WireError::Closed);
            }
            filled += received.bytes;
        }
        let mut payload = vec![0; payload_len(header)?];
        let mut filled = 0;
        while filled < payload.len() {
            self.arm(deadline)?;
            match (&self.stream).read(&mut payload[filled..]) {
                Ok(0) => return Err(WireError::Closed),
                Ok(count) => filled += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(timeout_or_io(error)),
            }
        }
        Ok((decode(&payload)?, fds))
    }

    fn arm(&self, deadline: Option<Instant>) -> Result<(), WireError> {
        let timeout = match deadline {
            None => None,
            Some(deadline) => Some(
                deadline
                    .checked_duration_since(Instant::now())
                    .filter(|left| !left.is_zero())
                    .ok_or(WireError::Timeout)?,
            ),
        };
        if timeout != self.armed.get() {
            self.stream.set_read_timeout(timeout)?;
            self.armed.set(timeout);
        }
        Ok(())
    }
}

impl AsFd for Channel {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

/// Runs a send again when a signal interrupts it before any data moved.
/// Receives retry through `Channel::arm` instead, to keep their deadline.
fn retry<T>(mut call: impl FnMut() -> rustix::io::Result<T>) -> Result<T, WireError> {
    loop {
        match call() {
            Err(rustix::io::Errno::INTR) => {}
            result => return result.map_err(|error| timeout_or_io(error.into())),
        }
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
    use std::io::{Seek, Write};
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    use super::*;
    use crate::wire::{HostMessage, PROTOCOL_VERSION};

    fn pair() -> (Channel, Channel) {
        let (a, b) = UnixStream::pair().unwrap();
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
        let result = retry(|| {
            calls += 1;
            if calls < 3 {
                Err(rustix::io::Errno::INTR)
            } else {
                Ok(calls)
            }
        });
        assert_eq!(result.unwrap(), 3);
        assert!(matches!(
            retry::<()>(|| Err(rustix::io::Errno::AGAIN)),
            Err(WireError::Timeout)
        ));
        assert!(matches!(
            retry::<()>(|| Err(rustix::io::Errno::CONNRESET)),
            Err(WireError::Closed)
        ));
        assert!(matches!(
            retry::<()>(|| Err(rustix::io::Errno::BADF)),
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
