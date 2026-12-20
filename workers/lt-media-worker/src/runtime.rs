use std::fs::File;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::sync::Arc;

use lt_format_api::ProviderError;
use lt_format_api::stream::{
    BackendKind, BoundInfo, FrameArena, FrameLayout, MAX_RATE_MILLI, MIN_RATE_MILLI, PcmRing,
    SLOTS, STREAM_PROTOCOL, StreamHost, StreamWorker,
};
use lt_format_api::transport::Channel;
use lt_format_api::wire::{Confinement, WORKER_FD, WORKER_FD_ENV, WireError};
use lt_source::{ByteSource, FileSource, Window};

use crate::backend::{Backend, HwPolicy, backend_for_hw};
use crate::output::Output;

/// A source the host passed as a descriptor and a byte range.
fn source_from(fd: OwnedFd, offset: u64, len: u64) -> Result<Arc<dyn ByteSource>, ProviderError> {
    let file = FileSource::from_file(File::from(fd))
        .map_err(|error| ProviderError::Corrupt(format!("source descriptor: {error}")))?;
    let window = Window::new(file, offset, len)
        .map_err(|error| ProviderError::Corrupt(format!("source range: {error}")))?;
    Ok(Arc::new(window))
}

struct Session {
    send: Channel,
    backend: Box<dyn Backend>,
    output: Option<Output>,
    opened: bool,
    /// Nothing but the hello has been exchanged, so `Confine` may come.
    fresh: bool,
}

/// Whether this process runs a single thread, so confinement covers every
/// thread it will ever have.
fn single_threaded() -> bool {
    std::fs::read_dir("/proc/self/task").is_ok_and(|tasks| tasks.count() == 1)
}

/// Confines the process when the backend works confined and nothing but
/// this thread runs yet; reports what is in force either way. The runtime
/// duplicates the socket and the shared memory descriptors it already holds
/// for its threads, and nothing else beyond the codec workers' policy.
fn confine(backend: &dyn Backend) -> Confinement {
    if backend.confinable() && single_threaded() {
        lt_codec_worker::confine_with(lt_codec_worker::Allowances { duplicate: true }).report
    } else {
        Confinement::default()
    }
}

fn expect_fds(fds: &[OwnedFd], count: usize, what: &'static str) -> Result<(), WireError> {
    if fds.len() == count {
        Ok(())
    } else {
        Err(WireError::Descriptors(what))
    }
}

impl Session {
    fn bind(
        &mut self,
        caps: &lt_format_api::stream::StreamCaps,
        mut fds: Vec<OwnedFd>,
    ) -> Result<(), WireError> {
        expect_fds(
            &fds,
            if caps.audio.is_some() { 2 } else { 1 },
            "bind needs the frame arena and, with audio, the ring",
        )?;
        let reply = |result: Result<BoundInfo, ProviderError>, send: &Channel| {
            send.send(&StreamWorker::Bound(result), &[])
        };
        if !self.opened || self.output.is_some() {
            reply(
                Err(ProviderError::OutputRejected(
                    "bind needs one open and no earlier bind".into(),
                )),
                &self.send,
            )?;
            return Err(WireError::Protocol("bind out of order"));
        }
        let ring_fd = if caps.audio.is_some() {
            fds.pop()
        } else {
            None
        };
        let arena_fd = fds.pop().expect("a descriptor count was checked");
        let mapped = FrameLayout::new(caps.max_width, caps.max_height, SLOTS)
            .map_err(|error| error.to_string())
            .and_then(|layout| {
                FrameArena::map(&arena_fd, layout).map_err(|error| format!("frame arena: {error}"))
            })
            .and_then(|arena| {
                let writer = match (&ring_fd, caps.audio) {
                    (Some(fd), Some(format)) => {
                        let ring = PcmRing::map(fd, format)
                            .map_err(|error| format!("pcm ring: {error}"))?;
                        let lead = u64::from(caps.audio_lead_ms)
                            * u64::from(format.sample_rate)
                            * u64::from(format.bytes_per_frame())
                            / 1000;
                        Some(ring.writer(usize::try_from(lead).unwrap_or(usize::MAX)))
                    }
                    _ => None,
                };
                Ok((arena, writer))
            });
        let (arena, writer) = match mapped {
            Ok(mapped) => mapped,
            Err(why) => {
                reply(Err(ProviderError::OutputRejected(why)), &self.send)?;
                return Err(WireError::Protocol("bind failed"));
            }
        };
        let stride = arena.layout().row_stride();
        let send = Channel::new(self.send.stream().try_clone()?);
        let output = Output::new(send, arena, writer, 0);
        match self.backend.bind(caps, output.clone()) {
            Ok(()) => {
                // The backend's threads may already be decoding, but their
                // events wait for the stream to open, so `Bound` is the
                // first thing the host reads. Every later message goes
                // through `output`, the stream's one writer.
                output.reply(&StreamWorker::Bound(Ok(BoundInfo {
                    slots: SLOTS,
                    row_stride: stride,
                })));
                output.open_stream();
                self.output = Some(output);
                Ok(())
            }
            Err(error) => {
                output.shutdown();
                output.reply(&StreamWorker::Bound(Err(error)));
                Err(WireError::Protocol("backend refused to bind"))
            }
        }
    }
}

/// Serves one stream on `stream` until the host closes it.
///
/// # Errors
///
/// Protocol violations by the host and socket failures; a clean close is
/// `Ok`.
pub fn serve(
    stream: UnixStream,
    make: impl FnOnce(BackendKind) -> Result<Box<dyn Backend>, ProviderError>,
) -> Result<(), WireError> {
    let recv = Channel::new(stream.try_clone()?);
    let send = Channel::new(stream);
    let (hello, fds) = recv.recv::<StreamHost>(None)?;
    expect_fds(&fds, 0, "hello takes no descriptor")?;
    let StreamHost::Hello {
        protocol,
        backend: kind,
    } = hello
    else {
        return Err(WireError::Protocol("expected hello"));
    };
    if protocol != STREAM_PROTOCOL {
        return Err(WireError::StreamVersion(protocol));
    }
    let backend = match make(kind) {
        Ok(backend) => backend,
        Err(error) => {
            send.send(&StreamWorker::Failed(error), &[])?;
            return Err(WireError::Protocol("backend unavailable"));
        }
    };
    send.send(
        &StreamWorker::HelloAck {
            protocol: STREAM_PROTOCOL,
            backend: kind,
            library: backend.library(),
        },
        &[],
    )?;
    let mut session = Session {
        send,
        backend,
        output: None,
        opened: false,
        fresh: true,
    };
    let result = session.run(&recv);
    if let Some(output) = &session.output {
        output.shutdown();
    }
    result
}

impl Session {
    fn run(&mut self, recv: &Channel) -> Result<(), WireError> {
        loop {
            let (message, fds) = match recv.recv::<StreamHost>(None) {
                Ok(received) => received,
                Err(WireError::Closed) => return Ok(()),
                Err(error) => return Err(error),
            };
            // Bind counts its own descriptors, which depend on its caps.
            match &message {
                StreamHost::Bind(_) => {}
                StreamHost::Open { .. } => expect_fds(&fds, 1, "open needs one source")?,
                _ => expect_fds(&fds, 0, "descriptor on a message that takes none")?,
            }
            self.handle(message, fds)?;
        }
    }

    fn handle(&mut self, message: StreamHost, mut fds: Vec<OwnedFd>) -> Result<(), WireError> {
        let fresh = std::mem::replace(&mut self.fresh, false);
        match message {
            StreamHost::Hello { .. } => Err(WireError::Protocol("second hello")),
            StreamHost::Confine => {
                if !fresh {
                    return Err(WireError::Protocol("confine after the media was opened"));
                }
                let confinement = confine(self.backend.as_ref());
                self.send.send(&StreamWorker::Confined(confinement), &[])
            }
            StreamHost::Describe => {
                if !self.opened {
                    return Err(WireError::Protocol("describe before open"));
                }
                let details = self.backend.details();
                match &self.output {
                    Some(output) => {
                        output.reply(&StreamWorker::Described(details));
                        Ok(())
                    }
                    None => self.send.send(&StreamWorker::Described(details), &[]),
                }
            }
            StreamHost::Colour(target) => {
                if !self.opened || self.output.is_some() {
                    return Err(WireError::Protocol("colour outside open and bind"));
                }
                let chosen = self.backend.set_colour(target);
                self.send.send(&StreamWorker::ColourSet(chosen), &[])
            }
            StreamHost::Open {
                offset,
                len,
                name_hint,
            } => {
                if self.opened {
                    return Err(WireError::Protocol("second open"));
                }
                let fd = fds.pop().expect("one descriptor was checked");
                let opened = source_from(fd, offset, len)
                    .and_then(|source| self.backend.open(source, name_hint.as_deref()));
                self.opened = opened.is_ok();
                self.send.send(&StreamWorker::Opened(opened), &[])
            }
            StreamHost::Bind(caps) => self.bind(&caps, fds),
            StreamHost::Play => {
                self.bound()?;
                self.backend.play();
                Ok(())
            }
            StreamHost::Pause => {
                self.bound()?;
                self.backend.pause();
                Ok(())
            }
            StreamHost::Seek {
                generation,
                pts_us,
                mode,
            } => {
                let output = self.begin(generation)?;
                let result = self.backend.seek(generation, pts_us, mode);
                self.settle(&output, result)
            }
            StreamHost::SelectTrack {
                generation,
                kind,
                id,
                pts_us,
            } => {
                let output = self.begin(generation)?;
                let result = self.backend.select_track(generation, kind, id, pts_us);
                self.settle(&output, result)
            }
            StreamHost::SetRate { milli } => {
                let output = self.bound()?;
                if !(MIN_RATE_MILLI..=MAX_RATE_MILLI).contains(&milli) {
                    return Err(WireError::Protocol("rate outside 0.25x to 4x"));
                }
                let result = self.backend.set_rate(milli);
                self.settle(&output, result)
            }
            StreamHost::Release { slot } => {
                let output = self.bound()?;
                output
                    .release(slot)
                    .map_err(|_| WireError::Protocol("host released a slot it did not own"))
            }
            StreamHost::StatsRequest => {
                let output = self.bound()?;
                output.reply(&StreamWorker::Stats(output.stats()));
                Ok(())
            }
            StreamHost::Tick(_) => Err(WireError::Protocol("tick is only for a scene worker")),
            StreamHost::Grant { .. } => Err(WireError::Protocol("grant outside a scene request")),
        }
    }

    fn bound(&self) -> Result<Output, WireError> {
        self.output
            .clone()
            .ok_or(WireError::Protocol("command before bind"))
    }

    /// Makes `generation` current after checking it is newer.
    fn begin(&self, generation: u32) -> Result<Output, WireError> {
        let output = self.bound()?;
        if generation <= output.generation() {
            return Err(WireError::Protocol("generation did not grow"));
        }
        output.begin_generation(generation);
        Ok(output)
    }

    /// A backend that cannot do what was asked ends the stream loudly.
    fn settle(&self, output: &Output, result: Result<(), ProviderError>) -> Result<(), WireError> {
        if let Err(error) = result {
            output.fail(error);
        }
        Ok(())
    }
}

/// A worker binary's whole `main`: connect on [`WORKER_FD`], handshake and
/// serve until the host closes the connection using [`HwPolicy::Software`].
pub fn run() -> ExitCode {
    run_with(HwPolicy::default())
}

/// Like [`run`], configuring the backend with `hw`.
pub fn run_with(hw: HwPolicy) -> ExitCode {
    if std::env::var(WORKER_FD_ENV)
        .ok()
        .and_then(|value| value.parse::<i32>().ok())
        != Some(WORKER_FD)
    {
        eprintln!("{WORKER_FD_ENV} must be {WORKER_FD}; start this worker through lt-format-host");
        return ExitCode::FAILURE;
    }
    // A crashing worker must close its socket at once rather than wait for a
    // core dump, and a non-dumpable process cannot be ptraced either.
    // SAFETY: PR_SET_DUMPABLE takes an integer and touches no memory.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) } == -1 {
        eprintln!(
            "PR_SET_DUMPABLE failed: {}",
            std::io::Error::last_os_error()
        );
        return ExitCode::FAILURE;
    }
    // SAFETY: the supervisor placed the connected socket on WORKER_FD and
    // announced it through WORKER_FD_ENV; nothing else owns that number.
    let stream = UnixStream::from(unsafe { OwnedFd::from_raw_fd(WORKER_FD) });
    lt_codec_worker::keep_profile();
    match serve(stream, move |kind| backend_for_hw(kind, hw)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("lt-media-worker: {error}");
            ExitCode::FAILURE
        }
    }
}
