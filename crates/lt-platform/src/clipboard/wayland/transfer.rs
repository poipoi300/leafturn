//! Writing one paste's bytes into the pipe the pasting client handed over.
//!
//! The pipe is non-blocking and the worker polls it with every other
//! descriptor, so a slow or stuck reader never holds up the Wayland
//! connection, other pastes, or the caller. A reader that takes nothing for
//! [`STALL`] loses its paste.

use std::{
    fs::File,
    io::{self, Write},
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    sync::Arc,
    time::{Duration, Instant},
};

/// How long a reader may take no bytes before its paste is abandoned.
pub(super) const STALL: Duration = Duration::from_secs(10);

/// Where a transfer stands after it was given a chance to write.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Progress {
    /// Every byte is written; dropping the transfer closes the pipe.
    Done,
    /// The pipe is full; poll it for room.
    Waiting,
    /// The reader went away or stalled; dropping the transfer closes the pipe.
    Abandoned,
}

/// One paste in flight.
#[derive(Debug)]
pub(super) struct Transfer {
    pipe: File,
    data: Arc<[u8]>,
    written: usize,
    deadline: Instant,
}

impl Transfer {
    /// Takes over the write end of a paste's pipe.
    pub(super) fn start(pipe: OwnedFd, data: Arc<[u8]>, now: Instant) -> io::Result<Self> {
        rustix::io::ioctl_fionbio(&pipe, true)?;
        Ok(Self {
            pipe: File::from(pipe),
            data,
            written: 0,
            deadline: now + STALL,
        })
    }

    /// Writes as much as the pipe takes now.
    pub(super) fn advance(&mut self, now: Instant) -> Progress {
        while self.written < self.data.len() {
            match self.pipe.write(&self.data[self.written..]) {
                Ok(0) => return Progress::Abandoned,
                Ok(count) => {
                    self.written += count;
                    self.deadline = now + STALL;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    return if now < self.deadline {
                        Progress::Waiting
                    } else {
                        Progress::Abandoned
                    };
                }
                // A closed reader (EPIPE; Rust ignores SIGPIPE) or a broken pipe.
                Err(_) => return Progress::Abandoned,
            }
        }
        Progress::Done
    }

    /// When the reader runs out of time to take more bytes.
    pub(super) const fn deadline(&self) -> Instant {
        self.deadline
    }
}

impl AsFd for Transfer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.pipe.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    fn bytes(len: usize) -> Arc<[u8]> {
        (0..=u8::MAX).cycle().take(len).collect()
    }

    #[test]
    fn a_reader_receives_every_byte_across_many_partial_writes() {
        let data = bytes(1 << 20);
        let (mut reader, writer) = io::pipe().unwrap();
        let now = Instant::now();
        let mut transfer = Transfer::start(writer.into(), Arc::clone(&data), now).unwrap();
        assert_eq!(transfer.deadline(), now + STALL);
        // Nobody reads yet, so the first write fills the pipe whatever the
        // scheduler does once the reader starts.
        let mut progress = transfer.advance(now);
        assert_eq!(
            progress,
            Progress::Waiting,
            "a 1 MiB payload must overflow the pipe buffer"
        );
        let collector = std::thread::spawn(move || {
            let mut received = Vec::new();
            reader.read_to_end(&mut received).unwrap();
            received
        });
        while progress == Progress::Waiting {
            let mut fds = [rustix::event::PollFd::new(
                &transfer,
                rustix::event::PollFlags::OUT,
            )];
            rustix::event::poll(&mut fds, None).unwrap();
            progress = transfer.advance(Instant::now());
        }
        assert_eq!(progress, Progress::Done);
        drop(transfer);
        assert_eq!(collector.join().unwrap(), &*data);
    }

    #[test]
    fn an_empty_payload_is_done_at_once() {
        let (_reader, writer) = io::pipe().unwrap();
        let mut transfer = Transfer::start(writer.into(), Arc::from([]), Instant::now()).unwrap();
        assert_eq!(transfer.advance(Instant::now()), Progress::Done);
    }

    #[test]
    fn a_reader_that_stops_reading_is_abandoned_after_the_stall() {
        let (_reader, writer) = io::pipe().unwrap();
        let start = Instant::now();
        let mut transfer = Transfer::start(writer.into(), bytes(1 << 20), start).unwrap();
        assert_eq!(transfer.advance(start), Progress::Waiting);
        let filled = transfer.deadline();
        assert_eq!(
            transfer.advance(filled - Duration::from_millis(1)),
            Progress::Waiting
        );
        assert_eq!(transfer.advance(filled), Progress::Abandoned);
    }

    #[test]
    fn a_reader_that_closes_its_end_is_abandoned() {
        let (reader, writer) = io::pipe().unwrap();
        drop(reader);
        let mut transfer = Transfer::start(writer.into(), bytes(16), Instant::now()).unwrap();
        assert_eq!(transfer.advance(Instant::now()), Progress::Abandoned);
    }

    #[test]
    fn a_descriptor_that_refuses_writes_is_abandoned() {
        let read_only = File::open("/dev/null").unwrap();
        let mut transfer = Transfer::start(read_only.into(), bytes(1), Instant::now()).unwrap();
        assert_eq!(transfer.advance(Instant::now()), Progress::Abandoned);
    }
}
