//! Hostile and damaged documents: every one ends in a typed error or a
//! bounded render, never a panic or a runaway allocation.

use super::common;

use common::*;
use lt_format_api::{DecodeTarget, Limit, ProviderError};
use lt_pdf::PdfConfig;
use pdf_fixtures::hostile;

fn expect_open(provider: &mut lt_pdf::PdfProvider, bytes: &[u8]) -> Result<Opened, ProviderError> {
    let mut session = open(provider, bytes)?;
    let description = session.describe()?;
    Ok(Opened {
        session,
        description,
    })
}

#[test]
fn files_that_are_not_pdfs_are_corrupt_or_truncated() {
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        for bytes in [hostile::not_a_pdf(), b"%PDF-1.7\n".to_vec(), Vec::new()] {
            match open(&mut provider, &bytes) {
                Err(ProviderError::Corrupt(_) | ProviderError::Truncated) => {}
                other => panic!("{name}: {} bytes gave {:?}", bytes.len(), other.map(drop)),
            }
        }
    }
}

#[test]
fn truncated_and_misindexed_files_open_what_can_be_read_or_fail_typed() {
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        for bytes in [
            hostile::truncated(120),
            hostile::truncated(900),
            hostile::bad_xref(),
        ] {
            match expect_open(&mut provider, &bytes) {
                Ok(mut opened) => {
                    for page in 0..opened.description.page_count {
                        // Either a frame or a typed error; the point is no panic.
                        let _ = opened.page(page, DecodeTarget::Scaled(64));
                    }
                }
                Err(ProviderError::Corrupt(_) | ProviderError::Truncated) => {}
                Err(other) => panic!("{name}: {other:?}"),
            }
        }
    }
}

#[test]
fn encrypted_files_ask_for_a_password() {
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        assert_eq!(
            open(&mut provider, &hostile::encrypted()).err(),
            Some(ProviderError::PasswordRequired),
            "{name}"
        );
    }
}

#[test]
fn absurd_page_boxes_become_bounded_pages() {
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        let mut huge = Opened::new(&mut provider, &hostile::huge_media_box());
        let geometry = huge.geometry(0);
        assert!(
            geometry.width <= geometry.max_edge && geometry.height <= geometry.max_edge,
            "{name}"
        );
        assert_eq!(geometry.width, geometry.height, "{name}");
        let frame = huge.page(0, DecodeTarget::Scaled(64)).unwrap();
        assert_eq!((frame.shape.width, frame.shape.height), (64, 64), "{name}");
        // A box with no area is a blank page in each backend's default size.
        let mut flat = Opened::new(&mut provider, &hostile::zero_media_box());
        assert!(flat.geometry(0).width >= 1, "{name}");
        assert!(flat.page(0, DecodeTarget::Scaled(32)).is_ok(), "{name}");
        // Numbers that are not numbers: PDFium falls back to a default page,
        // hayro drops the page and then has none, which is a typed error.
        match expect_open(&mut provider, &hostile::nonsense_media_box()) {
            Ok(mut odd) => assert!(odd.page(0, DecodeTarget::Scaled(32)).is_ok(), "{name}"),
            Err(ProviderError::Corrupt(_)) => {}
            Err(other) => panic!("{name}: {other:?}"),
        }
    }
}

#[test]
fn a_page_count_that_lies_does_not_become_the_count() {
    for mut provider in providers(PdfConfig::default()) {
        let opened = Opened::new(&mut provider, &hostile::page_count_lie());
        assert_eq!(opened.description.page_count, 1);
    }
}

#[test]
fn page_counts_beyond_the_limit_are_refused() {
    let config = PdfConfig {
        max_pages: 100,
        ..PdfConfig::default()
    };
    for mut provider in providers(config) {
        let name = provider.backend_name();
        assert_eq!(
            open(&mut provider, &hostile::many_pages(101)).err(),
            Some(ProviderError::LimitExceeded(Limit::Entries)),
            "{name}"
        );
        assert!(
            open(&mut provider, &hostile::many_pages(100)).is_ok(),
            "{name}"
        );
    }
}

#[test]
fn inputs_beyond_the_size_limit_are_refused_by_the_backend_that_holds_them() {
    let config = PdfConfig {
        max_input_bytes: 1000,
        ..PdfConfig::default()
    };
    let hayro = providers(config).into_iter().next().unwrap();
    let mut hayro = hayro;
    assert_eq!(hayro.backend_name(), "hayro");
    assert_eq!(
        open(&mut hayro, &pdf_fixtures::sample()).err(),
        Some(ProviderError::LimitExceeded(Limit::ReadBytes))
    );
}

#[test]
fn page_trees_that_are_deep_or_circular_do_not_overflow_or_hang() {
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        for bytes in [hostile::deep_page_tree(3000), hostile::page_tree_cycle()] {
            match expect_open(&mut provider, &bytes) {
                Ok(mut opened) => {
                    assert!(opened.description.page_count <= 2, "{name}");
                    let _ = opened.page(0, DecodeTarget::Scaled(32));
                }
                Err(ProviderError::Corrupt(_)) => {}
                Err(other) => panic!("{name}: {other:?}"),
            }
        }
    }
}

#[test]
fn looping_bookmarks_end_within_the_entry_bound() {
    let config = PdfConfig {
        max_outline_entries: 50,
        ..PdfConfig::default()
    };
    for mut provider in providers(config) {
        let name = provider.backend_name();
        let mut opened = Opened::new(&mut provider, &hostile::outline_cycle(4));
        let entries = opened.session.outline(0, 1000).unwrap().entries;
        assert!(entries.len() <= 50, "{name}: {}", entries.len());
        assert!(
            entries
                .iter()
                .all(|entry| entry.depth <= 16 && entry.page.is_none_or(|page| page == 0))
        );
    }
}

#[test]
fn a_form_that_draws_itself_finishes() {
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        let mut opened = Opened::new(&mut provider, &hostile::recursive_form());
        let frame = opened.page(0, DecodeTarget::Scaled(100)).unwrap();
        assert_eq!(
            (frame.shape.width, frame.shape.height),
            (100, 100),
            "{name}"
        );
    }
}
