//! Exercise archive listing and still decode through the provider registry.

use std::path::{Path, PathBuf};

use lt_format_host::book::{Book, BookError};
use lt_format_host::registry::{Executor, Registration, Registry};
use lt_png::PngProvider;
use lt_provider_zip::{NamePolicy, ZipProvider};

fn sample(extension: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/kill-test")
        .join(format!("sample.{extension}"))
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

fn archives() -> Registry {
    let mut archives = Registry::default();
    archives
        .register(Registration {
            provider: Box::new(ZipProvider::new(NamePolicy::Utf8)),
            executor: Executor::Builtin,
            priority: 0,
        })
        .unwrap();
    archives
}

#[test]
fn cbz_follows_central_directory_order_and_decodes_each_duplicate() {
    let mut book = Book::open(&sample("cbz"), &mut archives(), stills()).unwrap();
    let pages = [
        ("page 10.png", [0xff, 0xed, 0xca, 0xff]),
        ("chapter/page 2.PNG", [0xd9, 0xe9, 0xef, 0xff]),
        ("page 10.png", [0xed, 0xdc, 0xcf, 0xff]),
    ];
    assert_eq!(book.count().get(), pages.len());
    for (index, (name, pixel)) in pages.into_iter().enumerate() {
        assert_eq!(book.name(index), Some(name));
        let decoded = book.decode(index).unwrap();
        assert_eq!(
            (decoded.frame.shape.width, decoded.frame.shape.height),
            (400, 560)
        );
        assert_eq!(decoded.frame.pixels[..4], pixel);
        assert_eq!(decoded.orientation, 0);
    }
    assert_eq!(book.name(3), None);
    assert!(matches!(book.decode(3), Err(BookError::Provider(_))));
}

#[test]
fn a_book_without_matching_still_formats_is_a_clear_error() {
    let result = Book::open(&sample("cbz"), &mut archives(), Registry::default());
    assert!(matches!(result, Err(BookError::Empty)));
}
