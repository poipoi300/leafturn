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

/// A two-page document with an outline, for the document extension calls.
struct Pages {
    info: lt_format_api::ProviderInfo,
}

impl Pages {
    fn new() -> Self {
        Self {
            info: lt_format_api::ProviderInfo {
                id: "test.pages".into(),
                version: "1".into(),
                media: vec![lt_format_api::MediaClass::Document],
                extensions: Vec::new(),
            },
        }
    }
}

struct PagesSession;

impl FormatProvider for Pages {
    fn info(&self) -> &lt_format_api::ProviderInfo {
        &self.info
    }

    fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(ProbeResult::NOT_MINE)
    }

    fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        Ok(Box::new(PagesSession))
    }
}

impl Session for PagesSession {
    fn describe(&mut self) -> Result<lt_format_api::Description, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn decode(&mut self, _: &DecodeRequest, _: &mut dyn FrameSink) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn page_geometry(&mut self, index: u32) -> Result<lt_format_api::PageGeometry, ProviderError> {
        if index > 1 {
            return Err(ProviderError::OutputRejected("no such page".into()));
        }
        Ok(lt_format_api::PageGeometry {
            width: 4,
            height: 2,
            max_edge: 64,
        })
    }

    fn decode_view(
        &mut self,
        view: &lt_format_api::PageView,
        sink: &mut dyn FrameSink,
    ) -> Result<(), ProviderError> {
        sink.reserve(FrameShape {
            width: view.window.width,
            height: view.window.height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Opaque,
        })?;
        sink.write_rows(
            0,
            &vec![9; (view.window.width * view.window.height * 4) as usize],
        )?;
        sink.commit()
    }

    fn outline(
        &mut self,
        cursor: u64,
        limit: u32,
    ) -> Result<lt_format_api::OutlinePage, ProviderError> {
        let entries = (cursor..2)
            .take(limit as usize)
            .map(|n| lt_format_api::OutlineEntry {
                title: format!("bookmark {n}"),
                depth: 0,
                page: Some(u32::try_from(n).unwrap()),
            })
            .collect::<Vec<_>>();
        let end = cursor + entries.len() as u64;
        let next = (end < 2).then_some(end);
        Ok(lt_format_api::OutlinePage { entries, next })
    }
}

#[test]
fn document_calls_round_trip_and_a_view_lands_in_the_arena() {
    let host = Host::start_provider(1 << 20, Pages::new());
    host.open(3, Mode::Tile);
    assert_eq!(
        host.ask(&HostMessage::PageGeometry {
            session: 3,
            index: 1
        }),
        WorkerMessage::Geometry(Ok(lt_format_api::PageGeometry {
            width: 4,
            height: 2,
            max_edge: 64
        }))
    );
    assert!(matches!(
        host.ask(&HostMessage::PageGeometry {
            session: 3,
            index: 2
        }),
        WorkerMessage::Geometry(Err(ProviderError::OutputRejected(_)))
    ));
    let WorkerMessage::Outlined(Ok(first)) = host.ask(&HostMessage::Outline {
        session: 3,
        cursor: 0,
        limit: 1,
    }) else {
        panic!("outline failed")
    };
    assert_eq!((first.entries.len(), first.next), (1, Some(1)));
    let WorkerMessage::Outlined(Ok(rest)) = host.ask(&HostMessage::Outline {
        session: 3,
        cursor: 1,
        limit: 8,
    }) else {
        panic!("outline failed")
    };
    assert_eq!(
        (rest.entries[0].title.as_str(), rest.next),
        ("bookmark 1", None)
    );
    let view = lt_format_api::PageView {
        index: 0,
        edge: 16,
        window: lt_format_api::Region {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        },
    };
    let WorkerMessage::Reserve(shape) = host.ask(&HostMessage::DecodeView { session: 3, view })
    else {
        panic!("expected a reservation")
    };
    assert_eq!((shape.width, shape.height), (2, 2));
    assert!(matches!(
        host.ask(&HostMessage::SinkReply(Ok(()))),
        WorkerMessage::WriteRows {
            first_row: 0,
            bytes: 16
        }
    ));
    assert_eq!(
        host.ask(&HostMessage::SinkReply(Ok(()))),
        WorkerMessage::Commit
    );
    assert_eq!(
        host.ask(&HostMessage::SinkReply(Ok(()))),
        WorkerMessage::Decoded(Ok(()))
    );
    let mut pixels = [0; 16];
    host.arena.read_at(&mut pixels, 0).unwrap();
    assert_eq!(pixels, [9; 16]);
    assert_eq!(
        host.ask(&HostMessage::PageGeometry {
            session: 99,
            index: 0
        }),
        WorkerMessage::Geometry(Err(ProviderError::SessionExpired))
    );
    host.finish().unwrap();
}

#[test]
fn an_invocation_without_a_channel_does_not_call_the_provider() {
    struct UnreachableProvider;

    impl FormatProvider for UnreachableProvider {
        fn info(&self) -> &lt_format_api::ProviderInfo {
            panic!("provider called before the worker environment was checked");
        }

        fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
            unreachable!()
        }

        fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
            unreachable!()
        }
    }

    assert!(std::env::var_os(WORKER_FD_ENV).is_none());
    assert_eq!(run(UnreachableProvider), ExitCode::FAILURE);
}

/// An archive whose members report packed progress while they are read.
struct Seeker {
    info: lt_format_api::ProviderInfo,
}

impl Seeker {
    fn new() -> Self {
        Self {
            info: lt_format_api::ProviderInfo {
                id: "test.seeker".into(),
                version: "1".into(),
                media: vec![lt_format_api::MediaClass::Archive],
                extensions: Vec::new(),
            },
        }
    }
}

struct SeekerSession;

impl FormatProvider for Seeker {
    fn info(&self) -> &lt_format_api::ProviderInfo {
        &self.info
    }

    fn member_checkpoints(&self) -> bool {
        true
    }

    fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
        Ok(ProbeResult::NOT_MINE)
    }

    fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
        Ok(Box::new(SeekerSession))
    }
}

impl Session for SeekerSession {
    fn describe(&mut self) -> Result<lt_format_api::Description, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    fn decode(&mut self, _: &DecodeRequest, _: &mut dyn FrameSink) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Member `token` holds `token + 1` bytes, whatever the host asks for.
    fn read_member(&mut self, token: u64, _: u32) -> Result<Vec<u8>, ProviderError> {
        let len = usize::try_from(token)
            .map_err(|_| ProviderError::OutputRejected("no such member".into()))?;
        Ok(vec![7; len + 1])
    }

    fn read_member_with(
        &mut self,
        token: u64,
        max_bytes: u32,
        checkpoint: &mut lt_format_api::MemberCheckpoint<'_>,
    ) -> Result<Vec<u8>, ProviderError> {
        for packed in [0, 4] {
            checkpoint(lt_format_api::MemberProgress { packed, total: 8 })?;
        }
        self.read_member(token, max_bytes)
    }
}

const SEEK: HostMessage = HostMessage::ReadMemberWith {
    session: 1,
    token: 3,
    max_bytes: 16,
};

#[test]
fn checkpointed_member_reads_need_the_capability_first() {
    let host = Host::start_provider(4096, Seeker::new());
    assert_eq!(host.open(1, Mode::Tile), WorkerMessage::Opened(Ok(())));
    host.channel.send(&SEEK, &[]).unwrap();
    assert!(matches!(
        host.finish(),
        Err(WireError::Protocol(
            "member checkpoints were not negotiated"
        ))
    ));
}

#[test]
fn checkpointed_member_reads_wait_for_each_reply_and_stay_bounded() {
    let host = Host::start_provider(4096, Seeker::new());
    assert_eq!(
        host.ask(&lt_format_api::wire::member_checkpoint_probe()),
        WorkerMessage::MemberCheckpoints
    );
    assert_eq!(host.open(1, Mode::Tile), WorkerMessage::Opened(Ok(())));
    assert!(matches!(
        host.ask(&HostMessage::ReadMember {
            session: 1,
            token: 1,
            max_bytes: 1,
        }),
        WorkerMessage::MemberRead(Err(ProviderError::OutputRejected(_)))
    ));

    assert_eq!(
        host.ask(&SEEK),
        WorkerMessage::MemberCheckpoint(lt_format_api::MemberProgress {
            packed: 0,
            total: 8
        })
    );
    // The first packed bytes always reach the host, however soon they come.
    assert_eq!(
        host.ask(&HostMessage::SinkReply(Ok(()))),
        WorkerMessage::MemberCheckpoint(lt_format_api::MemberProgress {
            packed: 4,
            total: 8
        })
    );
    assert_eq!(
        host.ask(&HostMessage::SinkReply(Ok(()))),
        WorkerMessage::MemberRead(Ok(4))
    );
    let mut bytes = [0; 4];
    host.arena.read_exact_at(&mut bytes, 0).unwrap();
    assert_eq!(bytes, [7; 4]);

    // A host that answers a checkpoint with anything but its reply has
    // broken the protocol: the worker stops instead of reading on.
    assert!(matches!(
        host.ask(&SEEK),
        WorkerMessage::MemberCheckpoint(_)
    ));
    host.channel
        .send(&HostMessage::Close { session: 1 }, &[])
        .unwrap();
    assert!(matches!(
        host.finish(),
        Err(WireError::Protocol("expected member checkpoint reply"))
    ));
}
