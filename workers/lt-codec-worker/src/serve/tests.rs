use std::io::Write;
use std::os::fd::AsFd;
use std::thread::JoinHandle;

use lt_fault::{EDGE, FaultProvider, Mode};
use lt_format_api::wire::Confinement;
use lt_format_api::{AlphaMode, DecodeRequest, DecodeTarget, PixelFormat, ProbeResult};

use super::*;

fn memfd(bytes: &[u8], len: u64) -> File {
    let fd = rustix::fs::memfd_create("serve-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    let mut file = File::from(fd);
    file.write_all(bytes).unwrap();
    file.set_len(len.max(bytes.len() as u64)).unwrap();
    file
}

struct Host {
    channel: Channel,
    arena: File,
    worker: JoinHandle<Result<(), WireError>>,
}

impl Host {
    fn start(arena_bytes: u64) -> Self {
        Self::start_provider(arena_bytes, FaultProvider::default())
    }

    fn start_provider(arena_bytes: u64, mut provider: impl FormatProvider + 'static) -> Self {
        let expected_id = provider.info().id.clone();
        let (ours, theirs) = UnixStream::pair().unwrap();
        let worker = std::thread::spawn(move || {
            let channel = Channel::new(theirs);
            let info = provider.info().clone();
            let mut arena = handshake(&channel, &info)?;
            serve(&mut provider, &channel, &mut arena)
        });
        let channel = Channel::new(ours);
        let arena = memfd(&[], arena_bytes);
        let hello = HostMessage::Hello {
            protocol: PROTOCOL_VERSION,
            arena_bytes,
            confine: true,
        };
        channel.send(&hello, &[arena.as_fd()]).unwrap();
        let (ack, _) = channel.recv::<WorkerMessage>(None).unwrap();
        let WorkerMessage::HelloAck {
            protocol,
            info,
            confinement,
        } = ack
        else {
            panic!("{ack:?}")
        };
        assert_eq!(
            (protocol, info.id.as_str()),
            (PROTOCOL_VERSION, expected_id.as_str())
        );
        assert_eq!(
            confinement,
            Confinement::default(),
            "a multi-threaded process is never half-confined"
        );
        Self {
            channel,
            arena,
            worker,
        }
    }

    fn ask(&self, message: &HostMessage) -> WorkerMessage {
        self.channel.send(message, &[]).unwrap();
        self.channel.recv(None).unwrap().0
    }

    fn open(&self, session: u32, mode: Mode) -> WorkerMessage {
        let source = memfd(&mode.source(), 0);
        self.channel
            .send(
                &HostMessage::Open {
                    session,
                    len: Some(16),
                },
                &[source.as_fd()],
            )
            .unwrap();
        self.channel.recv(None).unwrap().0
    }

    fn finish(self) -> Result<(), WireError> {
        drop(self.channel);
        self.worker.join().unwrap()
    }
}

const FULL: DecodeRequest = DecodeRequest {
    index: 0,
    target: DecodeTarget::Full,
};

#[test]
fn every_call_round_trips_and_pixels_land_in_the_arena() {
    let host = Host::start(4 << 20);
    let WorkerMessage::Probed(Ok(ProbeResult { score: 100, .. })) = host.ask(&HostMessage::Probe {
        head: Mode::Tile.source(),
        name_hint: None,
    }) else {
        panic!("probe failed")
    };
    assert_eq!(host.open(7, Mode::Tile), WorkerMessage::Opened(Ok(())));
    assert_eq!(
        host.ask(&HostMessage::ReadMember {
            session: 7,
            token: 0,
            max_bytes: 32
        }),
        WorkerMessage::MemberRead(Err(ProviderError::Unsupported))
    );
    let WorkerMessage::Described(Ok(description)) = host.ask(&HostMessage::Describe { session: 7 })
    else {
        panic!("describe failed")
    };
    assert_eq!(
        (description.width, description.format),
        (EDGE, PixelFormat::Rgba8)
    );
    let WorkerMessage::Reserve(shape) = host.ask(&HostMessage::Decode {
        session: 7,
        request: FULL,
    }) else {
        panic!("expected a reservation")
    };
    assert_eq!(
        (shape.width, shape.height, shape.alpha),
        (EDGE, EDGE, AlphaMode::Opaque)
    );
    let mut rows = 0;
    let commit = loop {
        match host.ask(&HostMessage::SinkReply(Ok(()))) {
            WorkerMessage::WriteRows { first_row, bytes } => {
                assert_eq!(first_row, rows);
                rows += u32::try_from(bytes / u64::from(EDGE * 4)).unwrap();
            }
            other => break other,
        }
    };
    assert_eq!((commit, rows), (WorkerMessage::Commit, EDGE));
    assert_eq!(
        host.ask(&HostMessage::SinkReply(Ok(()))),
        WorkerMessage::Decoded(Ok(()))
    );
    let mut last = [0; 4];
    let offset = u64::from(EDGE * EDGE * 4 - 4);
    host.arena.read_at(&mut last, offset).unwrap();
    assert_eq!(last, lt_fault::pixel(EDGE - 1, EDGE - 1));
    host.channel
        .send(&HostMessage::Close { session: 7 }, &[])
        .unwrap();
    assert_eq!(
        host.ask(&HostMessage::Describe { session: 7 }),
        WorkerMessage::Described(Err(ProviderError::SessionExpired))
    );
    host.finish().unwrap();
}

#[test]
fn sink_rejections_reach_the_provider() {
    let host = Host::start(4 << 20);
    host.open(1, Mode::Tile);
    host.ask(&HostMessage::Decode {
        session: 1,
        request: FULL,
    });
    let rejected = ProviderError::OutputRejected("no".into());
    assert_eq!(
        host.ask(&HostMessage::SinkReply(Err(rejected.clone()))),
        WorkerMessage::Decoded(Err(rejected))
    );
    host.finish().unwrap();
}

#[test]
fn writes_outside_the_arena_are_still_announced_for_the_host_to_reject() {
    let host = Host::start(1024);
    host.open(1, Mode::Tile);
    host.ask(&HostMessage::Decode {
        session: 1,
        request: FULL,
    });
    let write = host.ask(&HostMessage::SinkReply(Ok(())));
    assert_eq!(
        write,
        WorkerMessage::WriteRows {
            first_row: 0,
            bytes: u64::from(EDGE * 64 * 4)
        }
    );
    assert!(
        matches!(host.finish(), Err(WireError::Closed)),
        "a host gone mid-decode ends the worker"
    );
}

#[test]
fn listings_and_unknown_sessions_answer_typed() {
    let host = Host::start(4096);
    host.open(2, Mode::List);
    let WorkerMessage::Listed(Ok(page)) = host.ask(&HostMessage::List {
        session: 2,
        cursor: 0,
        limit: 3,
    }) else {
        panic!("list failed")
    };
    assert_eq!((page.entries.len(), page.next), (3, Some(3)));
    assert_eq!(
        host.ask(&HostMessage::List {
            session: 9,
            cursor: 0,
            limit: 1
        }),
        WorkerMessage::Listed(Err(ProviderError::SessionExpired))
    );
    assert_eq!(
        host.ask(&HostMessage::Decode {
            session: 9,
            request: FULL
        }),
        WorkerMessage::Decoded(Err(ProviderError::SessionExpired))
    );
    let source = memfd(b"nope", 0);
    host.channel
        .send(
            &HostMessage::Open {
                session: 3,
                len: None,
            },
            &[source.as_fd()],
        )
        .unwrap();
    assert_eq!(
        host.channel.recv::<WorkerMessage>(None).unwrap().0,
        WorkerMessage::Opened(Err(ProviderError::Unsupported))
    );
    host.finish().unwrap();
}

#[test]
fn fd_sources_read_bounded_and_report_io_errors() {
    let source = FdSource {
        file: memfd(b"abcdef", 0),
        len: Some(6),
    };
    let mut buf = [0; 4];
    assert_eq!(source.read_at(4, &mut buf), Ok(2));
    assert_eq!(&buf[..2], b"ef");
    assert_eq!(source.len(), Some(6));
    let mut big = vec![0; MAX_READ_BYTES as usize + 1];
    assert_eq!(source.read_at(0, &mut big), Err(ReadError::TooLarge));
    let (socket, _peer) = UnixStream::pair().unwrap();
    let unreadable = FdSource {
        file: File::from(OwnedFd::from(socket)),
        len: None,
    };
    assert!(matches!(
        unreadable.read_at(0, &mut buf),
        Err(ReadError::Io(_))
    ));
}

fn expect_protocol_error(send: impl FnOnce(&Channel)) -> WireError {
    let host = Host::start(4096);
    send(&host.channel);
    host.finish().unwrap_err()
}

#[test]
fn protocol_violations_end_the_worker() {
    assert!(matches!(
        expect_protocol_error(|channel| channel
            .send(&HostMessage::SinkReply(Ok(())), &[])
            .unwrap()),
        WireError::Protocol(_)
    ));
    assert!(matches!(
        expect_protocol_error(|channel| channel
            .send(
                &HostMessage::Hello {
                    protocol: PROTOCOL_VERSION,
                    arena_bytes: 0,
                    confine: false
                },
                &[]
            )
            .unwrap()),
        WireError::Protocol(_)
    ));
    assert!(matches!(
        expect_protocol_error(|channel| channel
            .send(
                &HostMessage::Open {
                    session: 0,
                    len: None
                },
                &[]
            )
            .unwrap()),
        WireError::Descriptors(_)
    ));
    let stray = memfd(b"", 0);
    assert!(matches!(
        expect_protocol_error(|channel| channel
            .send(&HostMessage::Close { session: 0 }, &[stray.as_fd()])
            .unwrap()),
        WireError::Descriptors(_)
    ));
    let host = Host::start(4 << 20);
    host.open(1, Mode::Tile);
    host.ask(&HostMessage::Decode {
        session: 1,
        request: FULL,
    });
    host.channel
        .send(&HostMessage::Close { session: 1 }, &[])
        .unwrap();
    assert!(matches!(
        host.finish().unwrap_err(),
        WireError::Protocol("request during a sink call")
    ));
}

#[test]
fn a_bad_hello_is_refused() {
    let refuse = |hello: HostMessage, fds: &[std::os::fd::BorrowedFd<'_>]| {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let worker = std::thread::spawn(move || {
            let channel = Channel::new(theirs);
            handshake(&channel, &FaultProvider::default().info().clone()).map(drop)
        });
        Channel::new(ours).send(&hello, fds).unwrap();
        worker.join().unwrap().unwrap_err()
    };
    let arena = memfd(&[], 16);
    let hello = |protocol, arena_bytes| HostMessage::Hello {
        protocol,
        arena_bytes,
        confine: false,
    };
    assert!(matches!(
        refuse(hello(PROTOCOL_VERSION + 1, 16), &[arena.as_fd()]),
        WireError::Version(_)
    ));
    assert!(matches!(
        refuse(hello(PROTOCOL_VERSION, 16), &[]),
        WireError::Descriptors(_)
    ));
    assert!(matches!(
        refuse(hello(PROTOCOL_VERSION, 17), &[arena.as_fd()]),
        WireError::Descriptors(_)
    ));
    assert!(matches!(
        refuse(HostMessage::Close { session: 0 }, &[]),
        WireError::Protocol(_)
    ));
}

#[test]
fn run_refuses_to_start_outside_the_supervisor() {
    // SAFETY: nextest runs each test in its own process, and no other
    // thread of this test reads the environment.
    unsafe { std::env::remove_var(WORKER_FD_ENV) };
    assert_eq!(run(FaultProvider::default()), ExitCode::FAILURE);
}

#[test]
fn native_member_reads_fill_the_arena_only_within_the_agreed_budget() {
    let host = Host::start_provider(
        4096,
        lt_provider_zip::ZipProvider::new(lt_provider_zip::NamePolicy::Utf8),
    );
    let sample = include_bytes!("../../../../fixtures/kill-test/sample.cbz");
    let source = memfd(sample, 0);
    host.channel
        .send(
            &HostMessage::Open {
                session: 7,
                len: Some(sample.len() as u64),
            },
            &[source.as_fd()],
        )
        .unwrap();
    assert_eq!(
        host.channel.recv::<WorkerMessage>(None).unwrap().0,
        WorkerMessage::Opened(Ok(()))
    );
    let read = |max_bytes| {
        host.ask(&HostMessage::ReadMember {
            session: 7,
            token: 1,
            max_bytes,
        })
    };
    assert_eq!(
        read(4097),
        WorkerMessage::MemberRead(Err(ProviderError::LimitExceeded(Limit::OutputBytes)))
    );
    assert_eq!(
        read(26),
        WorkerMessage::MemberRead(Err(ProviderError::LimitExceeded(Limit::OutputBytes)))
    );
    assert_eq!(read(27), WorkerMessage::MemberRead(Ok(27)));
    let mut bytes = [0; 27];
    host.arena.read_exact_at(&mut bytes, 0).unwrap();
    assert_eq!(&bytes, b"Leafturn generated fixture\n");
    assert!(host.finish().is_ok());
}
