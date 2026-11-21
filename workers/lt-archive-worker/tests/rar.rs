//! Open RAR through the same confined process and shared arena as the reader.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};

use lt_format_api::{ByteSource, FormatProvider, Limit, ProviderError};
use lt_format_host::{
    book::{Book, MEMBER_BYTES},
    registry::{Executor, Registration, Registry},
    source::FileSource,
    worker::{WorkerProvider, WorkerSpec},
};
use lt_png::PngProvider;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbr")
}

fn worker() -> WorkerProvider {
    let mut spec = WorkerSpec::new(env!("CARGO_BIN_EXE_lt-archive-worker").into());
    spec.arena_bytes = u64::from(MEMBER_BYTES);
    WorkerProvider::start(spec).expect("confined archive worker starts")
}

#[test]
fn confined_cbr_preserves_entry_order_across_forward_and_backward_turns() {
    let mut archives = Registry::default();
    archives
        .register(Registration {
            provider: Box::new(worker()),
            executor: Executor::Worker,
            priority: 0,
        })
        .unwrap();
    let mut stills = Registry::default();
    stills
        .register(Registration {
            provider: Box::new(PngProvider::default()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    let mut book = Book::open(&fixture(), &mut archives, stills).unwrap();
    assert_eq!(book.count(), 3);
    for (index, name, pixel) in [
        (0, "page 10.png", [0xff, 0xed, 0xca, 0xff]),
        (1, "chapter/page 2.PNG", [0xd9, 0xe9, 0xef, 0xff]),
        (2, "page 10.png", [0xed, 0xdc, 0xcf, 0xff]),
        (0, "page 10.png", [0xff, 0xed, 0xca, 0xff]),
        (2, "page 10.png", [0xed, 0xdc, 0xcf, 0xff]),
    ] {
        assert_eq!(book.name(index).as_deref(), Some(name));
        assert_eq!(book.decode(index).unwrap().frame.pixels[..4], pixel);
    }
}

#[test]
fn worker_reads_only_the_requested_member_and_applies_both_output_caps() {
    let mut worker = worker();
    assert_eq!(
        worker.probe(b"not rar", Some("sample.cbr")).unwrap().score,
        0
    );
    let source = FileSource::open(&fixture()).unwrap();
    assert!(source.descriptor().is_some());
    let mut session = worker.open(Box::new(source)).unwrap();
    assert!(session.list(0, 0).unwrap().entries.is_empty());
    let first = session.list(0, 1).unwrap();
    assert_eq!(first.entries[0].token, 0);
    assert_eq!(first.next, Some(1));
    let rest = session.list(1, 10).unwrap();
    assert_eq!(
        rest.entries
            .iter()
            .map(|entry| entry.token)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(rest.next, None);
    assert_eq!(
        session.read_member(1, MEMBER_BYTES).unwrap(),
        b"Leafturn generated fixture\n"
    );
    assert_eq!(
        session.read_member(0, 1),
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
    assert_eq!(
        session.read_member(0, MEMBER_BYTES + 1),
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
    assert!(matches!(
        session.read_member(4, MEMBER_BYTES),
        Err(ProviderError::OutputRejected(_))
    ));
    assert!(
        session
            .read_member(0, MEMBER_BYTES)
            .unwrap()
            .starts_with(b"\x89PNG")
    );
    assert_eq!(session.describe(), Err(ProviderError::Unsupported));
}
