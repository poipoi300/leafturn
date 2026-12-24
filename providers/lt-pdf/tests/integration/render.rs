//! Rendering, geometry and outline behaviour of the provider on every
//! backend this machine has: hayro always, PDFium when `libpdfium` is found.

use super::common;

use common::*;
use lt_format_api::{
    DecodeTarget, FormatProvider, MAX_OUTLINE_DEPTH, MediaClass, OutlineEntry, PageGeometry,
    PageView, ProviderError,
};
use lt_pdf::PdfConfig;
use pdf_fixtures::{OutlineSpec, PageSpec, document, sample};

#[test]
fn a_document_describes_its_pages_and_the_first_page_size() {
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        let opened = Opened::new(&mut provider, &sample());
        let description = &opened.description;
        assert_eq!(description.page_count, 3, "{name}");
        assert_eq!(
            (description.width, description.height),
            (300, 400),
            "{name}"
        );
        assert!(description.modes.full && description.modes.scaled && description.modes.region);
        assert!(description.frames.is_empty());
        assert_eq!(description.orientation, 0);
        assert_eq!(provider.info().media, [MediaClass::Document]);
    }
}

#[test]
fn every_page_reports_its_own_rotated_size_and_a_ceiling() {
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        let mut opened = Opened::new(&mut provider, &sample());
        let ceiling = 32_768;
        assert_eq!(
            opened.geometry(0),
            PageGeometry {
                width: 300,
                height: 400,
                max_edge: ceiling
            },
            "{name}"
        );
        assert_eq!(
            (opened.geometry(1).width, opened.geometry(1).height),
            (800, 500),
            "{name}"
        );
        assert_eq!(
            (opened.geometry(2).width, opened.geometry(2).height),
            (300, 200),
            "{name}: 200x300 turned a quarter"
        );
        assert!(matches!(
            opened.session.page_geometry(3),
            Err(ProviderError::OutputRejected(_))
        ));
    }
}

#[test]
fn full_pages_have_their_own_colours_and_the_red_box_where_it_belongs() {
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        let mut opened = Opened::new(&mut provider, &sample());
        for index in 0..2_u32 {
            let frame = opened.page(index, DecodeTarget::Full).unwrap();
            let geometry = opened.geometry(index);
            assert_eq!(
                (frame.shape.width, frame.shape.height),
                (geometry.width, geometry.height),
                "{name} page {index}"
            );
            assert_page_colours(&frame, index as usize, &format!("{name} page {index}"));
        }
        // The third page is turned a quarter: the box moves with it.
        let turned = opened.page(2, DecodeTarget::Full).unwrap();
        assert!(
            near(at(&turned, 900, 900), pdf_fixtures::page_colour(2), 3),
            "{name}"
        );
        assert!(
            near(at(&turned, 200, 250), RED, 3),
            "{name} rotated red box"
        );
    }
}

#[test]
fn scaled_requests_follow_the_viewport_beyond_source_size_up_to_the_ceiling() {
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        let mut opened = Opened::new(&mut provider, &sample());
        let small = opened.page(1, DecodeTarget::Scaled(160)).unwrap();
        assert_eq!(
            (small.shape.width, small.shape.height),
            (160, 100),
            "{name}"
        );
        let large = opened.page(1, DecodeTarget::Scaled(3200)).unwrap();
        assert_eq!(
            (large.shape.width, large.shape.height),
            (3200, 2000),
            "{name}: past 800x500 source size"
        );
        assert_page_colours(&large, 1, name);
        // Crispness: the box edge is at 10% of the width at any scale.
        let edge = large.shape.width / 10;
        let row = large.shape.height * 8 / 10;
        assert!(near(
            pixel(&large, edge - 3, row),
            pdf_fixtures::page_colour(1),
            3
        ));
        assert!(near(pixel(&large, edge + 3, row), RED, 3));
    }
}

#[test]
fn scaled_requests_never_exceed_the_frame_pixel_budget() {
    let config = PdfConfig {
        max_pixels: 1_000_000,
        ..PdfConfig::default()
    };
    for mut provider in providers(config) {
        let mut opened = Opened::new(&mut provider, &sample());
        let frame = opened.page(0, DecodeTarget::Scaled(30_000)).unwrap();
        let pixels = u64::from(frame.shape.width) * u64::from(frame.shape.height);
        assert!(pixels <= 1_000_000, "{pixels}");
        assert!(
            pixels > 900_000,
            "still as sharp as the budget allows: {pixels}"
        );
    }
}

#[test]
fn regions_are_crops_of_the_full_page_in_source_coordinates() {
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        let mut opened = Opened::new(&mut provider, &sample());
        let whole = opened.page(0, DecodeTarget::Full).unwrap();
        let crop = region(20, 250, 150, 100);
        let part = opened.page(0, DecodeTarget::Region(crop)).unwrap();
        assert_eq!((part.shape.width, part.shape.height), (150, 100), "{name}");
        let mut differing = 0;
        for y in 0..crop.height {
            for x in 0..crop.width {
                let a = pixel(&part, x, y);
                let b = pixel(&whole, crop.x + x, crop.y + y);
                if (0..4).any(|c| a[c].abs_diff(b[c]) > 8) {
                    differing += 1;
                }
            }
        }
        assert!(differing < 30, "{name}: {differing} of 15000 pixels differ");
        assert!(matches!(
            opened.page(0, DecodeTarget::Region(region(200, 0, 101, 10))),
            Err(ProviderError::OutputRejected(_))
        ));
    }
}

#[test]
fn views_render_a_window_of_the_page_at_the_zoom_asked_for() {
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        let mut opened = Opened::new(&mut provider, &sample());
        // Page 0 at a longest edge of 4000: 3000 × 4000. The red box spans
        // x 300..1500 and y 2800..3600.
        let geometry = opened.geometry(0);
        assert_eq!(geometry.scaled(4000), (3000, 4000));
        let inside = opened
            .view(PageView {
                index: 0,
                edge: 4000,
                window: region(400, 2900, 64, 64),
            })
            .unwrap();
        assert_eq!(
            (inside.shape.width, inside.shape.height),
            (64, 64),
            "{name}"
        );
        assert!(
            (0..64).all(|y| (0..64).all(|x| near(pixel(&inside, x, y), RED, 3))),
            "{name}"
        );
        let straddle = opened
            .view(PageView {
                index: 0,
                edge: 4000,
                window: region(280, 3000, 40, 8),
            })
            .unwrap();
        assert!(
            near(pixel(&straddle, 5, 4), pdf_fixtures::page_colour(0), 3),
            "{name}"
        );
        assert!(near(pixel(&straddle, 35, 4), RED, 3), "{name}");
        let column = (0..40)
            .find(|&x| near(pixel(&straddle, x, 4), RED, 40))
            .unwrap();
        assert!(
            (19..=21).contains(&column),
            "{name}: edge at column {column}"
        );
        assert!(matches!(
            opened.view(PageView {
                index: 0,
                edge: 32_769,
                window: region(0, 0, 1, 1)
            }),
            Err(ProviderError::OutputRejected(_))
        ));
        assert!(matches!(
            opened.view(PageView {
                index: 0,
                edge: 4000,
                window: region(2990, 0, 11, 1)
            }),
            Err(ProviderError::OutputRejected(_))
        ));
    }
}

#[test]
fn a_window_over_the_pixel_budget_is_refused_before_rendering() {
    let config = PdfConfig {
        max_pixels: 10_000,
        ..PdfConfig::default()
    };
    for mut provider in providers(config) {
        let mut opened = Opened::new(&mut provider, &sample());
        let result = opened.view(PageView {
            index: 0,
            edge: 400,
            window: region(0, 0, 101, 100),
        });
        assert_eq!(
            result.err(),
            Some(ProviderError::LimitExceeded(
                lt_format_api::Limit::OutputBytes
            ))
        );
    }
}

fn entry(title: &str, depth: u8, page: Option<u32>) -> OutlineEntry {
    OutlineEntry {
        title: title.into(),
        depth,
        page,
    }
}

#[test]
fn the_outline_arrives_flattened_with_depth_titles_and_pages() {
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        let mut opened = Opened::new(&mut provider, &sample());
        let page = opened.session.outline(0, 100).unwrap();
        assert_eq!(
            page.entries,
            [
                entry("Part one", 0, Some(0)),
                entry("Chapter 1 · 章", 1, Some(0)),
                entry("Chapter 2", 1, Some(1)),
                entry("Part two", 0, Some(2)),
                entry("Nowhere", 0, None),
            ],
            "{name}"
        );
        assert_eq!(page.next, None);
        let first = opened.session.outline(0, 2).unwrap();
        assert_eq!((first.entries.len(), first.next), (2, Some(2)), "{name}");
        let rest = opened.session.outline(2, 100).unwrap();
        assert_eq!(rest.entries.len(), 3);
        assert_eq!(opened.session.outline(99, 10).unwrap().entries, []);
        assert!(
            opened.session.outline(0, 0).is_err(),
            "{name}: no room for an entry"
        );
        assert!(page.checked(0, 100, 3).is_ok());
    }
}

#[test]
fn a_document_without_an_outline_has_an_empty_one() {
    for mut provider in providers(PdfConfig::default()) {
        let mut opened = Opened::new(&mut provider, &pdf_fixtures::plain(2));
        assert_eq!(opened.session.outline(0, 10).unwrap().entries, []);
    }
}

#[test]
fn outline_depth_entry_and_title_bounds_hold() {
    let config = PdfConfig {
        max_outline_entries: 100,
        max_outline_depth: 3,
        ..PdfConfig::default()
    };
    for mut provider in providers(config) {
        let name = provider.backend_name();
        let mut deep = Opened::new(&mut provider, &pdf_fixtures::hostile::outline_deep(50));
        let entries = deep.session.outline(0, 1000).unwrap().entries;
        assert_eq!(entries.len(), 4, "{name}: depths 0..=3");
        assert!(entries.iter().all(|entry| entry.depth <= 3));
        let mut wide = Opened::new(&mut provider, &pdf_fixtures::hostile::outline_wide(300));
        let entries = wide.session.outline(0, 1000).unwrap().entries;
        assert_eq!(entries.len(), 100, "{name}");
        assert_eq!(MAX_OUTLINE_DEPTH, 32);
    }
}

#[test]
fn bookmarks_to_other_files_or_programs_have_no_page_and_are_not_followed() {
    for mut provider in providers(PdfConfig::default()) {
        let mut opened = Opened::new(&mut provider, &pdf_fixtures::hostile::scripted());
        let entries = opened.session.outline(0, 10).unwrap().entries;
        assert_eq!(entries, [entry("Launch", 0, None)]);
        // The page renders despite its scripts, links and open action.
        let frame = opened.page(0, DecodeTarget::Full).unwrap();
        assert_page_colours(&frame, 0, "scripted");
    }
}

#[test]
fn named_destinations_resolve_through_the_catalog() {
    use pdf_fixtures::Writer;
    let mut writer = Writer::new();
    let catalog = writer.reserve();
    let tree = writer.reserve();
    let page_a = writer.object(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>");
    let page_b = writer.object(b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>");
    let first = writer.reserve();
    let second = writer.reserve();
    let by_action = writer.reserve();
    writer.fill(
        first,
        format!("<< /Title (First) /Dest /intro /Next {second} 0 R >>").as_bytes(),
    );
    writer.fill(
        second,
        format!("<< /Title (Second) /Dest (chap2) /Next {by_action} 0 R >>").as_bytes(),
    );
    writer.fill(
        by_action,
        b"<< /Title (Action) /A << /S /GoTo /D /intro >> >>",
    );
    let outlines = writer.object(
        format!("<< /Type /Outlines /First {first} 0 R /Last {by_action} 0 R >>").as_bytes(),
    );
    writer.fill(
        tree,
        format!("<< /Type /Pages /Kids [{page_a} 0 R {page_b} 0 R] /Count 2 >>").as_bytes(),
    );
    writer.fill(
        catalog,
        format!(
            "<< /Type /Catalog /Pages {tree} 0 R /Outlines {outlines} 0 R \
             /Dests << /intro [{page_a} 0 R /Fit] >> \
             /Names << /Dests << /Names [(chap2) [{page_b} 0 R /Fit]] >> >> >>"
        )
        .as_bytes(),
    );
    let bytes = writer.finish(&format!("/Root {catalog} 0 R"));
    for mut provider in providers(PdfConfig::default()) {
        let name = provider.backend_name();
        let mut opened = Opened::new(&mut provider, &bytes);
        let entries = opened.session.outline(0, 10).unwrap().entries;
        let pages: Vec<(&str, Option<u32>)> = entries
            .iter()
            .map(|entry| (entry.title.as_str(), entry.page))
            .collect();
        assert_eq!(
            pages,
            [("First", Some(0)), ("Second", Some(1)), ("Action", Some(0))],
            "{name}"
        );
    }
}

#[test]
fn unknown_pages_and_zero_scaled_edges_are_rejected_cleanly() {
    for mut provider in providers(PdfConfig::default()) {
        let mut opened = Opened::new(&mut provider, &sample());
        assert!(opened.page(3, DecodeTarget::Full).is_err());
        assert!(matches!(
            opened.session.decode(
                &lt_format_api::DecodeRequest {
                    index: 0,
                    target: DecodeTarget::Scaled(0)
                },
                &mut lt_format_api::FrameBuf::new(lt_format_api::OutputContract {
                    size: lt_format_api::ExpectedSize::Exact {
                        width: 1,
                        height: 1
                    },
                    format: lt_format_api::PixelFormat::Rgba8,
                    alpha: lt_format_api::AlphaMode::Opaque,
                    max_bytes: 1 << 20,
                }),
            ),
            Err(ProviderError::OutputRejected(_))
        ));
    }
}

#[test]
fn big_documents_open_without_rendering_all_their_pages() {
    let pages: Vec<PageSpec> = (0..300)
        .map(|n| PageSpec::new(200.0 + f64::from(n), 300.0))
        .collect();
    let bytes = document(&pages, &[OutlineSpec::leaf("last", Some(299))]);
    for mut provider in providers(PdfConfig::default()) {
        let mut opened = Opened::new(&mut provider, &bytes);
        assert_eq!(opened.description.page_count, 300);
        assert_eq!(opened.geometry(299).width, 499);
        let frame = opened.page(299, DecodeTarget::Scaled(100)).unwrap();
        assert_page_colours(&frame, 299, "last page");
        assert_eq!(
            opened.session.outline(0, 5).unwrap().entries[0].page,
            Some(299)
        );
    }
}

#[test]
fn sessions_on_several_threads_share_one_pdfium_without_corrupting_each_other() {
    let mut threads = Vec::new();
    for thread in 0..4_usize {
        for mut provider in providers(PdfConfig::default()) {
            threads.push(std::thread::spawn(move || {
                let name = provider.backend_name();
                for round in 0..12 {
                    // Open, render, and drop on this thread, while the others do the same.
                    let mut opened = Opened::new(&mut provider, &sample());
                    let index = u32::try_from((thread + round) % 2).unwrap();
                    let frame = opened.page(index, DecodeTarget::Scaled(300)).unwrap();
                    assert_page_colours(&frame, index as usize, name);
                    let _ = opened.session.outline(0, 10).unwrap();
                }
            }));
        }
    }
    for thread in threads {
        thread.join().unwrap();
    }
}
