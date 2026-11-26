//! Recover damaged CBZ books through the confined archive worker, only when asked.
#![cfg(target_os = "linux")]

use std::io::Cursor;

use lt_format_api::{FormatProvider, ProviderError};
use lt_format_host::{
    book::{Book, BookError, MEMBER_BYTES, ZipOptions},
    registry::{Executor, Registration, Registry},
    worker::{WorkerProvider, WorkerSpec},
};
use lt_png::PngProvider;
use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};
use lt_provider_zip::{Encoding, NamePolicy};

const PNG: &[u8] = include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png");
const WIDE: &[u8] = include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-64-adam7.png");

fn spec(args: &[&str]) -> WorkerSpec {
    let mut spec = WorkerSpec::new(env!("CARGO_BIN_EXE_lt-archive-worker").into());
    spec.arena_bytes = u64::from(MEMBER_BYTES);
    spec.args = args.iter().map(Into::into).collect();
    spec
}

fn recovery() -> WorkerProvider {
    WorkerProvider::start(spec(&["--zip-recovery"])).expect("confined recovery worker starts")
}

fn stills() -> Registry {
    let mut stills = Registry::default();
    stills
        .register(Registration {
            provider: Box::new(PngProvider::default()),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    stills
}

/// A CBZ whose members include names that would escape an extraction
/// directory, and the offset of its central directory.
fn sound() -> (Vec<u8>, usize) {
    let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
    zip.add(MemberSpec::stored(b"page 1.png"), PNG).unwrap();
    zip.add(MemberSpec::stored(b"../escape.png"), PNG).unwrap();
    zip.add(MemberSpec::stored(b"/absolute.png"), PNG).unwrap();
    zip.add(MemberSpec::stored(b"C:/drive.png"), PNG).unwrap();
    zip.add(MemberSpec::stored(b"chapter/"), b"").unwrap();
    zip.add(
        MemberSpec {
            storage: Storage::Deflated,
            ..MemberSpec::stored(b"chapter/page 2.png")
        },
        WIDE,
    )
    .unwrap();
    // CP932 names without the UTF-8 flag: 第1話.png, then 表紙.png and
    // 噂.../001.png, whose 表 (0x95 0x5C) and 噂 (0x89 0x5C) end in the byte of `\`.
    for name in [
        b"\x91\xe6\x31\x98\x62.png".as_slice(),
        b"\x95\x5c\x8e\x86.png",
        b"\x89\x5c.../001.png",
    ] {
        zip.add(MemberSpec::stored(name), PNG).unwrap();
    }
    zip.add(MemberSpec::stored(b"notes.txt"), b"not a page")
        .unwrap();
    let bytes = zip.finish(b"", Zip64::Auto).unwrap().into_inner();
    let end = bytes.len() - 22;
    let directory = u32::from_le_bytes(bytes[end + 16..end + 20].try_into().unwrap());
    (bytes, directory as usize)
}

#[test]
fn damaged_directories_recover_only_safe_pages_and_only_when_asked() {
    let (bytes, directory) = sound();
    let end = bytes.len() - 22;
    let mut zeroed = bytes.clone();
    zeroed[directory..end].fill(0);
    let mut offset_lies = bytes.clone();
    offset_lies[end + 16..end + 20].copy_from_slice(&0_u32.to_le_bytes());
    let mut count_lies = bytes.clone();
    for field in [end + 8, end + 10] {
        count_lies[field..field + 2].copy_from_slice(&2_u16.to_le_bytes());
    }
    let second = bytes
        .windows(18)
        .position(|window| window == b"chapter/page 2.png")
        .unwrap();
    // The legacy names reach the host as stored and read in its ZIP name
    // policy, here Windows-31J for unflagged names that are not UTF-8.
    let all = [
        "page 1.png",
        "chapter/page 2.png",
        "第1話.png",
        "表紙.png",
        "噂.../001.png",
    ];
    let both = all.as_slice();
    let options = ZipOptions {
        names: NamePolicy::Auto {
            fallback: Encoding::for_label(b"shift_jis").unwrap(),
        },
        ..ZipOptions::default()
    };
    let cases = [
        ("missing directory", bytes[..directory].to_vec(), both),
        ("missing end record", bytes[..end].to_vec(), both),
        ("zeroed directory", zeroed, both),
        ("directory offset lies", offset_lies, both),
        ("entry count lies", count_lies, both),
        (
            "truncated member",
            bytes[..second + 60].to_vec(),
            &both[..1],
        ),
    ];
    let dir = tempfile::tempdir().unwrap();
    let mut worker = recovery();
    for (label, damaged, expected) in cases {
        let path = dir.path().join(format!("{label}.cbz"));
        std::fs::write(&path, damaged).unwrap();
        let refused = Book::open_zip(&path, stills(), &ZipOptions::default())
            .err()
            .unwrap_or_else(|| panic!("{label} opened without recovery"));
        assert!(matches!(refused, BookError::Zip(_)), "{label}: {refused}");

        let mut book = Book::recover_zip(&path, &mut worker, stills(), &options)
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        let names: Vec<_> = (0..book.count())
            .map(|index| book.name(index).unwrap().into_owned())
            .collect();
        assert_eq!(names, expected, "{label}");
        for (index, width) in [41, 64, 41, 41, 41]
            .into_iter()
            .take(expected.len())
            .enumerate()
        {
            assert_eq!(
                book.decode(index).unwrap().frame.shape.width,
                width,
                "{label}"
            );
        }
    }
}

#[test]
fn recovery_is_a_separate_mode_of_the_archive_worker() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing directory.cbz");
    let (bytes, directory) = sound();
    std::fs::write(&path, &bytes[..directory]).unwrap();
    // The RAR mode does not claim a ZIP, damaged or not.
    let mut rar = WorkerProvider::start(spec(&[])).unwrap();
    assert_eq!(rar.probe(&bytes, Some("book.cbz")).unwrap().score, 0);
    assert!(matches!(
        Book::recover_zip(&path, &mut rar, stills(), &ZipOptions::default()),
        Err(BookError::Provider(ProviderError::Unsupported))
    ));
    assert_eq!(recovery().info().id, "org.leafturn.zip-recovery");
    assert!(WorkerProvider::start(spec(&["--unknown-mode"])).is_err());
}
