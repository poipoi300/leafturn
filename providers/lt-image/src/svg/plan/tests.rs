use std::io::Cursor;

use resvg::usvg::{Options, Tree};

use super::*;
use crate::vp8l::tests::writer;

/// A 100 by 100 document of `body`.
fn document(body: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="100">{body}</svg>"#
    )
}

fn tree(body: &str) -> Tree {
    Tree::from_str(&document(body), &Options::default()).unwrap()
}

/// The device side of the 100 by 100 document at `scale`.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "test scales keep the side small and positive"
)]
fn side(scale: f32) -> u32 {
    ((100.0 * scale).round() as u32).max(1)
}

fn planned(body: &str, scale: f32) -> Result<Plan, ProviderError> {
    plan(
        tree(body).root(),
        Transform::from_scale(scale, scale),
        side(scale),
    )
}

fn peak(body: &str, scale: f32) -> Result<Peak, ProviderError> {
    planned(body, scale).map(|plan| plan.peak)
}

/// Nodes the first walk visits.
fn visits(body: &str, scale: f32) -> Result<u64, ProviderError> {
    let drawing = tree(body);
    let mut walk = Walk::new(None, u64::MAX);
    walk.nodes(
        drawing.root(),
        Scope::band(
            Transform::from_scale(scale, scale),
            Pass::banded(Bands::default()),
            side(scale),
        ),
    )?;
    Ok(walk.visits)
}

/// The nanoseconds `body` is priced at drawn at `scale` in bands of
/// `rows` rows.
fn priced(body: &str, scale: f32, rows: u32) -> Result<u64, ProviderError> {
    let drawing = tree(body);
    let transform = Transform::from_scale(scale, scale);
    let width = side(scale);
    let mut plan = plan(drawing.root(), transform, width)?;
    let bands = Bands {
        width,
        rows,
        count: width.div_ceil(rows),
    };
    plan.time(drawing.root(), transform, bands, u64::MAX)
}

/// What tiny-skia holds stroking `data` with a pen `width` wide at a
/// resolution of `res_scale`.
fn outline(data: &PathData, width: f32, res_scale: f32) -> u64 {
    let pen = Pen {
        width,
        round: false,
    };
    let verbs = stroke::outline(data, pen, Place::Exact { res_scale }, u64::MAX).unwrap();
    STROKE_BYTES + verbs * RENDER_VERB_BYTES
}

fn built(build: impl FnOnce(&mut resvg::tiny_skia::PathBuilder)) -> PathData {
    let mut builder = resvg::tiny_skia::PathBuilder::new();
    build(&mut builder);
    builder.finish().unwrap()
}

/// A rect: three lines and a close.
const RECT: u64 = 4 * FILL_BYTES;

/// The layer of a 10 by 10 rect in the 100 by 100 document: two more
/// pixels each way, `count` of them at once.
fn rect_layers(count: u64) -> Layers {
    Layers {
        area: count * 14 * 14 * 4,
        row: count * 14 * 4,
    }
}

#[test]
fn a_plain_drawing_holds_only_path_scratch() {
    // The rect's fill, then the path's fill and the wider stroke after it.
    let drawing = r#"<rect width="10" height="10"/><path d="M0 0 L50 50 L0 50" stroke="red"/>"#;
    let path = built(|builder| {
        builder.move_to(0.0, 0.0);
        builder.line_to(50.0, 50.0);
        builder.line_to(0.0, 50.0);
    });
    assert_eq!(
        peak(drawing, 1.0),
        Ok(Peak::bytes(RECT.max(outline(&path, 1.0, 1.0))))
    );
    assert_eq!(visits(drawing, 1.0), Ok(2));
    // A dashed stroke holds every dash, six line verbs and their edges:
    // 70.7 units cut every 2.
    let line = built(|builder| {
        builder.move_to(0.0, 0.0);
        builder.line_to(50.0, 50.0);
    });
    let dashed = peak(
        r#"<path d="M0 0 L50 50" fill="none" stroke="red" stroke-dasharray="1 1"/>"#,
        1.0,
    );
    assert_eq!(
        dashed,
        Ok(Peak::bytes(
            outline(&line, 1.0, 1.0) + 36 * 6 * DASH_LINE_BYTES
        ))
    );
    // A curve's dashes are curves; tiny-skia makes a million at most.
    let arch = built(|builder| {
        builder.move_to(0.0, 0.0);
        builder.cubic_to(0.0, 50.0, 50.0, 50.0, 50.0, 0.0);
    });
    let curved = peak(
        r#"<path d="M0 0 C0 50 50 50 50 0" fill="none" stroke="red" stroke-dasharray="1e-5 1e-5"/>"#,
        1.0,
    );
    assert_eq!(
        curved,
        Ok(Peak::bytes(
            outline(&arch, 1.0, 1.0) + 1_000_000 * CURVED_DASH_BYTES
        ))
    );
    assert_eq!(
        peak(r#"<rect width="10" height="10" visibility="hidden"/>"#, 1.0),
        Ok(Peak::default())
    );
}

#[test]
fn strokes_are_counted_at_the_device_resolution_and_huge_curves_refused() {
    let curve = r#"<path d="M0 0 C10 0 10 10 0 10" fill="none" stroke="red"/>"#;
    let data = built(|builder| {
        builder.move_to(0.0, 0.0);
        builder.cubic_to(10.0, 0.0, 10.0, 10.0, 0.0, 10.0);
    });
    for scale in [1.0, 4.0, 0.25] {
        assert_eq!(
            peak(curve, scale),
            Ok(Peak::bytes(outline(&data, 1.0, scale))),
            "{scale}"
        );
    }
    // Scaled past what the stroker can be trusted with, it is refused.
    assert_eq!(
        peak(curve, 4000.0),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    let wide = r#"<path d="M0 0 C10 0 10 10 0 10" fill="none" stroke="red" stroke-width="4e6"/>"#;
    assert_eq!(
        peak(wide, 1.0),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    // Lines are counted at any size.
    let line = r#"<path d="M0 0 L10 10" fill="none" stroke="red" stroke-width="0.01"/>"#;
    let straight = built(|builder| {
        builder.move_to(0.0, 0.0);
        builder.line_to(10.0, 10.0);
    });
    assert_eq!(
        peak(line, 1e6),
        Ok(Peak::bytes(outline(&straight, 0.01, 1e6)))
    );
    // A path drawn again under the same transform is counted once.
    let pattern = r#"<pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse"><path d="M0 0 C10 0 10 10 0 10" stroke="red"/></pattern>
        <rect width="9" height="9" fill="url(#p)"/><rect width="9" height="9" fill="url(#p)"/>"#;
    let drawing = tree(pattern);
    let mut walk = Walk::new(None, u64::MAX);
    walk.nodes(
        drawing.root(),
        Scope::band(Transform::identity(), Pass::banded(Bands::default()), 100),
    )
    .unwrap();
    assert_eq!((walk.outlines.len(), walk.stroked), (1, 1));
    assert_eq!(
        resolution(Transform::from_row(0.0, 3.0, -4.0, 0.0, 0.0, 0.0)),
        4.0
    );
    assert_eq!(resolution(Transform::from_scale(0.0, 0.0)), 1.0);
    assert_eq!(whole(f32::NAN), 0);
}

#[test]
fn stroking_work_is_bounded() {
    let curves = "C1 1 2 1 3 0 ".repeat(1000);
    let paths = format!(r#"<path d="M0 0 {curves}" stroke="red"/>"#).repeat(5);
    let drawing = tree(&paths);
    let mut walk = Walk::new(None, u64::MAX);
    walk.stroked = MAX_STROKED - 4000;
    assert_eq!(
        walk.nodes(
            drawing.root(),
            Scope::band(Transform::identity(), Pass::banded(Bands::default()), 100)
        ),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
    // Tracing edges is bounded the same way.
    let mut walk = Walk::new(Some(Bands::default()), u64::MAX);
    walk.traced = MAX_TRACED - 4000;
    assert_eq!(
        walk.nodes(
            drawing.root(),
            Scope::band(Transform::identity(), Pass::banded(Bands::default()), 100)
        ),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
}

#[test]
fn isolated_groups_clips_and_masks_hold_layers_together() {
    let layers = |body: &str| peak(body, 1.0).unwrap().layers;
    let shapes = r#"<rect width="10" height="10"/>"#;
    assert_eq!(
        layers(&format!(
            r#"<g opacity="0.5"><g opacity="0.5">{shapes}</g></g>"#
        )),
        rect_layers(2)
    );
    assert_eq!(
        layers(&format!(
            r#"<g opacity="0.5">{shapes}</g><g opacity="0.5">{shapes}</g>"#
        )),
        rect_layers(1)
    );
    let clip = r#"<clipPath id="c"><rect width="5" height="5"/></clipPath>"#;
    // The layer, then the clip's pixmap beside the mask made from it.
    assert_eq!(
        layers(&format!(r#"{clip}<g clip-path="url(#c)">{shapes}</g>"#)),
        rect_layers(3)
    );
    // A clipped `use` inside a clip path draws onto a pixmap of its own.
    let nested = format!(
        r##"{clip}<defs><rect id="s" width="5" height="5"/></defs>
        <clipPath id="d"><use xlink:href="#s" clip-path="url(#c)"/></clipPath>
        <g clip-path="url(#d)">{shapes}</g>"##
    );
    assert_eq!(layers(&nested), rect_layers(1 + 1 + (1 + 2)));
    let clipped_clip = format!(
        r#"{clip}<clipPath id="e" clip-path="url(#c)"><rect width="5" height="5"/></clipPath><g clip-path="url(#e)">{shapes}</g>"#
    );
    assert_eq!(layers(&clipped_clip), rect_layers(1 + 1 + 2));
    let mask = r#"<mask id="m"><rect width="5" height="5" fill="white"/></mask>"#;
    // The layer, then the mask's pixmap beside the alpha mask.
    assert_eq!(
        layers(&format!(r#"{mask}<g mask="url(#m)">{shapes}</g>"#)),
        rect_layers(3)
    );
    let masked_mask = format!(
        r#"{mask}<mask id="n" mask="url(#m)"><rect width="5" height="5" fill="white"/></mask><g mask="url(#n)">{shapes}</g>"#
    );
    assert_eq!(layers(&masked_mask), rect_layers(1 + 1 + 2));
}

#[test]
fn layers_are_cut_to_five_bands_and_five_targets() {
    let wide = Extent {
        left: -1000,
        top: 0,
        right: 1000,
        bottom: 300,
    };
    // As wide as its window, five targets of 100 here, as tall as five bands.
    let layers = Layers::of(wide, 500);
    assert_eq!(
        layers,
        Layers {
            area: 500 * 4 * 300,
            row: 500 * 4
        }
    );
    assert_eq!(layers.bytes(10), 500 * 4 * 50);
    assert_eq!(layers.bytes(1000), layers.area);
    let other = Layers {
        area: 7,
        row: 9_000,
    };
    assert_eq!(
        layers.or(other),
        Layers {
            area: layers.area,
            row: 9_000
        }
    );
    assert_eq!(
        layers.and(other),
        Layers {
            area: layers.area + 7,
            row: 2_000 + 9_000
        }
    );
    let peak = Peak::layer(layers).and(Peak::bytes(5));
    assert_eq!(peak, Peak { layers, fixed: 5 });
    assert_eq!(peak.or(Peak::bytes(9)), Peak { layers, fixed: 9 });
}

#[test]
fn extents_round_out_and_name_the_rows_a_window_needs() {
    let bbox = NonZeroRect::from_xywh(10.5, 20.5, 30.2, 40.1).unwrap();
    assert_eq!(
        Extent::layer(bbox, false),
        Extent {
            left: 8,
            top: 18,
            right: 8 + 31 + 4,
            bottom: 18 + 41 + 4
        }
    );
    assert_eq!(
        Extent::layer(bbox, true),
        Extent {
            left: 10,
            top: 20,
            right: 10 + 31,
            bottom: 20 + 41
        }
    );
    let rect = Rect::from_ltrb(-0.5, 1.5, 2.5, 3.0).unwrap();
    assert_eq!(
        Extent::covering(rect),
        Extent {
            left: -1,
            top: 1,
            right: 3,
            bottom: 3
        }
    );
    // A window reaches two bands above its origin and three below, and
    // a band's shift may round a row either way.
    let rows = Extent {
        left: 0,
        top: 100,
        right: 10,
        bottom: 400,
    };
    assert_eq!(rows.contained(100), (301_u64).div_ceil(3));
    assert_eq!(rows.contained(400), (301_u64).div_ceil(2));
    assert_eq!(rows.contained(1000), (901_u64).div_ceil(2));
}

#[test]
fn bands_are_as_tall_as_the_windows_of_filtered_and_nested_layers_need() {
    let filtered = r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="10" width="50" height="61"><feFlood/></filter>
        <g filter="url(#f)"><rect width="10" height="10"/></g>"#;
    // Shown by a band, a filtered layer lies within two bands of it.
    let plan = planned(filtered, 1.0).unwrap();
    assert_eq!(plan.windows.rows, 31);
    assert!(plan.windows.whole.is_empty());
    // A layer two layers deep must lie in a window starting at its
    // parent's cut origin.
    let nested = r#"<g opacity=".5"><g opacity=".5"><g opacity=".5"><rect y="40" width="10" height="50"/></g></g></g>"#;
    let plan = planned(nested, 1.0).unwrap();
    let inner = Extent {
        left: -2,
        top: 38,
        right: 12,
        bottom: 92,
    };
    assert_eq!(plan.windows.rows, inner.contained(36));
    // A lighting filter's layer is never cut, in any band.
    let lit = r#"<filter id="l" filterUnits="userSpaceOnUse" x="0" y="20" width="50" height="30"><feDiffuseLighting><feDistantLight/></feDiffuseLighting></filter>
        <g filter="url(#l)"><rect width="10" height="10"/></g>"#;
    let plan = planned(lit, 1.0).unwrap();
    assert_eq!(plan.windows.whole, vec![(20, 50)]);
    assert!(plan.windows.spares(50, 2));
    // The fourth band's window starts at row 25.
    assert!(!plan.windows.spares(25, 4));
    // In a pattern's tile every layer must lie in the tile's window.
    let tiled = r#"<pattern id="p" width="10" height="90" patternUnits="userSpaceOnUse"><g opacity=".5"><rect y="80" width="5" height="5"/></g></pattern>
        <rect width="100" height="100" fill="url(#p)"/>"#;
    let plan = planned(tiled, 1.0).unwrap();
    assert_eq!(plan.windows.rows, (88_u64).div_ceil(3));
    // Too many unbroken layers to keep: only one band holds them all.
    let many = lit.repeat(MAX_WHOLE + 1);
    let plan = planned(&many, 1.0).unwrap();
    assert!(plan.windows.too_many);
    assert!(plan.windows.spares(100, 1));
    assert!(!plan.windows.spares(50, 2));
}

#[test]
fn a_lit_layer_rounding_beneath_a_move_needs_a_lone_band_or_is_refused() {
    let lit = |at: &str, opacity: &str| {
        format!(
            r#"<filter id="l" filterUnits="userSpaceOnUse" x="-{at}" y="-{at}" width="10" height="10"><feDiffuseLighting><feDistantLight/></feDiffuseLighting></filter>
            <g opacity="{opacity}"><g transform="translate({at} {at})" filter="url(#l)"><rect width="10" height="10"/></g></g>"#
        )
    };
    // At 0.3 the region's corner lands a ULP from row 0, which a band's
    // move may round either way; at 0.5 every term is exact.
    let plan = planned(&lit("0.3", "1"), 1.0).unwrap();
    assert!(plan.windows.lone);
    assert!(plan.windows.spares(100, 1));
    assert!(!plan.windows.spares(100, 2));
    assert!(!planned(&lit("0.5", "1"), 1.0).unwrap().windows.lone);
    // Within a translucent layer its move rounds the corner too.
    assert_eq!(
        planned(&lit("0.3", "0.5"), 1.0).map(|_| ()),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    assert!(planned(&lit("0.5", "0.5"), 1.0).is_ok());
}

#[test]
fn windows_spare_layers_that_straddle_no_window_edge() {
    let windows = Windows {
        rows: 0,
        whole: vec![(100, 150)],
        ..Windows::default()
    };
    // Bands of 60: 120 lies inside, the window of the band at 0 or 300
    // ends or starts there.
    assert!(!windows.spares(60, 10));
    // Bands of 50: the layer fills one band's rows exactly.
    assert!(windows.spares(50, 10));
    // Bands of 40 with two bands: 120 is three below the first band.
    assert!(!windows.spares(40, 2));
    // One band cuts nothing.
    assert!(windows.spares(60, 1));
    // Above the target, a window two bands above the first still cuts.
    let above = Windows {
        rows: 0,
        whole: vec![(-100, -40)],
        ..Windows::default()
    };
    assert!(!above.spares(50, 4));
    assert!(above.spares(200, 4));
}

#[test]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "tile sides are small whole numbers"
)]
fn pattern_tiles_follow_the_device_scale_and_nest() {
    let pattern = r#"<pattern id="p" width="40" height="20" patternUnits="userSpaceOnUse"><rect width="10" height="10"/></pattern>
        <rect width="100" height="100" fill="url(#p)"/>"#;
    // The tile, the rect drawn into it, and the rect it fills.
    for scale in [1.0, 2.0, 0.5] {
        let side = |length: f32| (length * scale).round() as u64;
        let tile = side(40.0) * side(20.0) * 4;
        assert_eq!(
            peak(pattern, scale),
            Ok(Peak::bytes(tile + RECT + RECT)),
            "{scale}"
        );
    }
    // A tile too thin to have a pixel is not drawn.
    let thin = r#"<pattern id="p" width="0.4" height="20" patternUnits="userSpaceOnUse"><rect width="10" height="10"/></pattern>
        <rect width="100" height="100" fill="url(#p)"/>"#;
    assert_eq!(peak(thin, 1.0), Ok(Peak::bytes(RECT)));
    // A tile of a pattern drawing with another holds that one's tile too.
    let nested = r#"<pattern id="q" width="10" height="10" patternUnits="userSpaceOnUse"><rect width="10" height="10"/></pattern>
        <pattern id="p" width="40" height="20" patternUnits="userSpaceOnUse"><rect width="10" height="10" fill="url(#q)"/></pattern>
        <rect width="100" height="100" stroke="url(#p)"/>"#;
    assert!(peak(nested, 2.0).unwrap().fixed >= (80 * 40 + 20 * 20) * 4);
    // A huge tile is priced as such, however small the document.
    let huge = r#"<pattern id="p" width="1000000" height="1000000" patternUnits="userSpaceOnUse"><rect width="1" height="1"/></pattern>
        <rect width="100" height="100" fill="url(#p)"/>"#;
    assert!(peak(huge, 1.0).unwrap().fixed >= 4_000_000_000_000);
    assert!(priced(huge, 1.0, 100).unwrap() >= 1_000_000_000_000 * time::TILE_NANOS);
}

#[test]
fn filters_hold_a_region_per_primitive_and_images_decode_whole() {
    let filter = r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100"><feFlood/><feOffset/></filter>
        <g filter="url(#f)"><rect width="10" height="10"/></g>"#;
    let region = 101 * 101 * 4;
    assert_eq!(
        peak(filter, 1.0),
        Ok(Peak {
            layers: Layers {
                area: 100 * 100 * 4,
                row: 100 * 4
            },
            fixed: region * (2 + 6)
        })
    );
    assert_eq!(peak(filter, 2.0).unwrap().fixed, 201 * 201 * 4 * (2 + 6));
    // An unclipped region of a million pixels a side holds too much, though
    // it runs only over its layer, at most five targets square.
    let huge = r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="1000000" height="1000000"><feFlood/></filter>
        <g filter="url(#f)"><rect width="10" height="10"/></g>"#;
    assert!(peak(huge, 1.0).unwrap().fixed > 1 << 40);
    let flood = time::FILTER_NANOS + time::PRIMITIVE_NANOS;
    assert!(priced(huge, 1.0, 100).unwrap() < 2 * 500 * 500 * flood);
    // An `feImage` renders its content into one more region.
    let image = r##"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100"><feImage xlink:href="#r"/></filter>
        <rect id="r" width="10" height="10"/><g filter="url(#f)"><rect width="10" height="10"/></g>"##;
    assert!(peak(image, 1.0).unwrap().fixed >= region * (1 + 6));
    assert!(priced(image, 1.0, 100).unwrap() > priced(filter, 1.0, 100).unwrap() / 2);
    let mut png = Vec::new();
    image::RgbaImage::new(10, 20)
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let data = super::super::tests::base64(&png);
    let raster =
        format!(r#"<image width="10" height="20" xlink:href="data:image/png;base64,{data}"/>"#);
    assert_eq!(
        peak(&raster, 1.0),
        Ok(Peak::bytes(
            // Two raw rows of 41 bytes, and 20 of them inflated.
            10 * 20 * 4 * 3 + 2 * 41 + PNG_DECODER_BYTES + 2 * 20 * 41
        ))
    );
    // Parsing drops nested SVG; were one here, the plan would refuse it.
    let nested = super::super::tests::base64(
        br#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>"#,
    );
    let svg = format!(
        r#"<image width="10" height="20" xlink:href="data:image/svg+xml;base64,{nested}"/>"#
    );
    assert_eq!(
        peak(&svg, 1.0),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
}

#[test]
fn filter_primitives_cost_their_measured_time_over_the_region() {
    let time = |primitive: &str, scale: f32| {
        let body = format!(
            r#"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100">{primitive}</filter>
            <g filter="url(#f)"><rect width="10" height="10"/></g>"#
        );
        priced(&body, scale, side(scale)).unwrap()
    };
    // Over the layer, the region within the target, each primitive costs
    // its nanoseconds a pixel more than a flood.
    let more = |primitive: &str, scale: f32, nanos: u64| {
        let pixels = u64::from(side(scale)).pow(2);
        assert_eq!(
            time(primitive, scale) - time("<feFlood/>", scale),
            pixels * nanos,
            "{primitive}"
        );
    };
    more(
        r#"<feTurbulence numOctaves="3"/>"#,
        1.0,
        3 * time::OCTAVE_NANOS,
    );
    // A radius of 3 at twice the size is a window of 12 cells a side.
    more(
        r#"<feMorphology radius="3"/>"#,
        2.0,
        12 * 12 * time::WINDOW_NANOS,
    );
    // A window is never wider than the region.
    more(
        r#"<feMorphology radius="1e6 1"/>"#,
        1.0,
        101 * 2 * time::WINDOW_NANOS,
    );
    let kernel = ["1"; 25].join(" ");
    more(
        &format!(r#"<feConvolveMatrix order="5" kernelMatrix="{kernel}"/>"#),
        1.0,
        25 * time::KERNEL_NANOS,
    );
    // A merge copies and draws each of its inputs.
    let inputs = r#"<feMergeNode in="SourceGraphic"/>"#.repeat(10);
    more(
        &format!("<feMerge>{inputs}</feMerge>"),
        1.0,
        10 * time::MERGE_NANOS,
    );
    // A small deviation runs as an IIR filter, a larger one as box blurs.
    more(
        r#"<feGaussianBlur stdDeviation="1"/>"#,
        1.0,
        time::IIR_BLUR_NANOS - time::PRIMITIVE_NANOS,
    );
    more(
        r#"<feGaussianBlur stdDeviation="1"/>"#,
        2.0,
        time::BOX_BLUR_NANOS - time::PRIMITIVE_NANOS,
    );
    more(
        r#"<feDropShadow stdDeviation="0.5"/>"#,
        1.0,
        time::IIR_BLUR_NANOS,
    );
}

#[test]
fn a_walk_visits_a_pattern_once_per_shape_it_fills_and_stops_past_the_limit() {
    let content = r#"<rect width="1" height="1"/>"#.repeat(1000);
    let pattern = format!(
        r#"<pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse">{content}</pattern>"#
    );
    let shapes = |count: usize| {
        format!(
            "{pattern}{}",
            r#"<rect width="9" height="9" fill="url(#p)"/>"#.repeat(count)
        )
    };
    assert_eq!(visits(&shapes(3), 1.0), Ok(3 * 1001));
    assert_eq!(
        visits(&shapes(4200), 1.0),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
}

#[test]
fn every_render_and_band_pixel_is_priced() {
    // An empty document is set up once and each band's pixels handed on.
    let empty = priced("", 1.0, 100).unwrap();
    assert_eq!(
        empty,
        time::RENDER_NANOS + 100 * 100 * time::BAND_PIXEL_NANOS
    );
    // The last band renders its full height past the target's bottom.
    assert_eq!(
        priced("", 1.0, 30).unwrap(),
        time::RENDER_NANOS + 100 * 30 * 4 * time::BAND_PIXEL_NANOS
    );
    // Pricing stops at the budget.
    let drawing = tree(r#"<rect width="10" height="10"/>"#);
    let mut plan = plan(drawing.root(), Transform::identity(), 100).unwrap();
    let bands = Bands {
        width: 100,
        rows: 100,
        count: 1,
    };
    assert_eq!(
        plan.time(drawing.root(), Transform::identity(), bands, 1000),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
}

#[test]
fn layers_cost_their_pixels_in_every_band_their_window_reaches() {
    let layer = r#"<g opacity=".5"><rect width="100" height="100"/></g>"#;
    let plain = r#"<rect width="100" height="100"/>"#;
    // One band: the layer is set up, cleared and composited once, and the
    // rect inside it may walk an edge row more, in the layer's margin.
    let pixels = 104 * 104;
    let once = time::NODE_NANOS
        + time::LAYER_NANOS
        + pixels * time::LAYER_PIXEL_NANOS
        + 100 * 100 * time::COMPOSITE_NANOS;
    let extra = priced(layer, 1.0, 100).unwrap() - priced(plain, 1.0, 100).unwrap();
    assert!(
        (once..=once + 4 * time::EDGE_NANOS).contains(&extra),
        "{extra} {once}"
    );
    // In bands of 10 rows every band's window reaches the whole layer.
    let banded = priced(layer, 1.0, 10).unwrap() - priced(plain, 1.0, 10).unwrap();
    assert!(banded > 10 * time::LAYER_NANOS + 10 * 50 * 104 * time::LAYER_PIXEL_NANOS);
    // A thousand translucent layers over the target cost each their pixels.
    let many = layer.repeat(1000);
    assert!(priced(&many, 1.0, 100).unwrap() > 1000 * pixels * time::LAYER_PIXEL_NANOS);
}

#[test]
fn rasters_decode_again_for_every_use_and_band() {
    let mut png = Vec::new();
    image::RgbaImage::new(64, 64)
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let data = super::super::tests::base64(&png);
    let uses = |count: usize| {
        format!(
            r##"<defs><image id="i" width="10" height="10" xlink:href="data:image/png;base64,{data}"/></defs>{}"##,
            r##"<use xlink:href="#i"/>"##.repeat(count)
        )
    };
    let decode = time::decode_nanos(
        &ImageKind::PNG(std::sync::Arc::new(png.clone())),
        64 * 64,
        0,
    );
    let one = priced(&uses(1), 1.0, 100).unwrap();
    let eleven = priced(&uses(11), 1.0, 100).unwrap();
    assert!(eleven - one >= 10 * decode, "{} {}", eleven - one, decode);
    // Each band reaching it decodes it again.
    let banded = priced(&uses(1), 1.0, 5).unwrap();
    assert!(banded - one >= decode);
}

#[test]
fn lossless_webp_codes_are_built_again_for_every_decode() {
    // A few kilobytes naming 300 groups of prefix codes, which image-webp
    // builds into about 21 MB in every decode.
    let webp = writer::still(&writer::adversarial(16, 16, 300, [10, 20, 30, 255]).write());
    let built = raster(&ImageKind::WEBP(std::sync::Arc::new(webp.clone())))
        .unwrap()
        .built;
    assert!(built > 20 << 20, "{built}");
    let data = super::super::tests::base64(&webp);
    let uses = |count: usize| {
        format!(
            r##"<defs><image id="i" width="16" height="16" xlink:href="data:image/webp;base64,{data}"/></defs>{}"##,
            r##"<use xlink:href="#i"/>"##.repeat(count)
        )
    };
    let one = priced(&uses(1), 1.0, 100).unwrap();
    let eleven = priced(&uses(11), 1.0, 100).unwrap();
    // Building took at least a quarter of a nanosecond a byte.
    assert!(
        eleven - one >= 10 * built / 4,
        "{} for 10 decodes building {built} bytes",
        eleven - one
    );
}

#[test]
fn hairlines_wide_pens_and_dashes_are_priced_by_their_outlines() {
    let path = |attributes: &str| {
        let drawing = tree(&format!(r#"<path d="M0 0 L100 100" {attributes}/>"#));
        let Some(Node::Path(path)) = drawing.root().children().first().cloned() else {
            panic!("no path");
        };
        path
    };
    let hair = path(r#"stroke="red""#);
    let stroke = hair.stroke().unwrap();
    assert!(hairline(&hair, stroke, Transform::identity()));
    assert!(!hairline(&hair, stroke, Transform::from_scale(2.0, 2.0)));
    assert!(hairline(&hair, stroke, Transform::from_scale(0.5, 1.0)));
    // Rotated, tiny-skia's quick length is a little longer.
    let turned = Transform::from_rotate(45.0).pre_scale(0.96, 0.96);
    assert!(!hairline(&hair, stroke, turned));
    let crisp = path(r#"stroke="red" shape-rendering="crispEdges""#);
    assert!(!hairline(
        &crisp,
        crisp.stroke().unwrap(),
        Transform::identity()
    ));
    assert!((spread(Transform::from_scale(3.0, 4.0)) - 5.0).abs() < 1e-6);
    assert!((spread(Transform::from_scale(0.0, 0.0)) - 1.0).abs() < 1e-6);
    // A miter reaches at most 89 half pens; past 1/4096 of reversing,
    // tiny-skia bevels.
    let miter = path(r#"stroke="red" stroke-width="4" stroke-miterlimit="1000""#);
    let nib = Nib::of(miter.stroke().unwrap(), Transform::identity());
    let pen = 4.0 * std::f32::consts::SQRT_2;
    assert_eq!(nib.pad, ceil(pen / 2.0) + 1);
    assert_eq!(nib.tip, ceil(89.0 * pen / 2.0) + 1);
    assert_eq!(nib.spike, whole((89.0f32 * 89.0 - 1.0).sqrt() / 2.0) + 2);
    assert_eq!((nib.join, nib.cap), (4, 1));
    let round = path(
        r#"stroke="red" stroke-width="80" stroke-linejoin="round" stroke-linecap="round" stroke-dasharray="1 2 3 4""#,
    );
    let nib = Nib::of(round.stroke().unwrap(), Transform::identity());
    let arcs = whole(80.0 * std::f32::consts::SQRT_2 / 8.0) + 8;
    assert_eq!((nib.tip, nib.spike), (nib.pad, 0));
    assert_eq!((nib.join, nib.cap, nib.period), (arcs + 2, arcs, 2));
    let bevel =
        path(r#"stroke="red" stroke-width="3" stroke-linejoin="bevel" stroke-linecap="square""#);
    let nib = Nib::of(bevel.stroke().unwrap(), Transform::identity());
    assert_eq!((nib.join, nib.cap, nib.dash_period), (3, 3, 0.0));
    // A hairline costs its steps; the same line two pixels wide costs its
    // outline's edges, and dashed, each dash more.
    let zigzag = |attributes: &str| {
        let points: String = (0..200)
            .map(|step| format!(" L{} {}", step / 2, if step % 2 == 0 { 0 } else { 100 }))
            .collect();
        format!(r#"<path d="M0 0{points}" fill="none" stroke="red" {attributes}/>"#)
    };
    let thin = priced(&zigzag(r#"stroke-width="0.5""#), 1.0, 100).unwrap();
    let wide = priced(&zigzag(r#"stroke-width="2""#), 1.0, 100).unwrap();
    let dashed = priced(
        &zigzag(r#"stroke-width="2" stroke-dasharray="3 3""#),
        1.0,
        100,
    )
    .unwrap();
    assert!(thin < wide && wide < dashed, "{thin} {wide} {dashed}");
}

#[test]
fn crossing_and_sub_pixel_edges_cost_more_than_their_rows() {
    // Thin slivers side by side make sub-pixel spans in every row.
    let slivers: String = (0..100)
        .map(|step| format!("M{step} 0h0.3v100h-0.3Z"))
        .collect();
    let bars: String = (0..50)
        .map(|step| format!("M{} 0h1v100h-1Z", step * 2))
        .collect();
    let sliver_time = priced(&format!(r#"<path d="{slivers}"/>"#), 1.0, 100).unwrap();
    let bar_time = priced(&format!(r#"<path d="{bars}"/>"#), 1.0, 100).unwrap();
    assert!(sliver_time > bar_time);
    // Lines all crossing one another in a few rows are moved past one
    // another, a pair at a time.
    let crossing: String = (0..400)
        .map(|step| {
            let x = f64::from(step) / 4.0;
            format!("M{x} 10L{} 12L{} 12Z", 100.0 - x, 99.9 - x)
        })
        .collect();
    let parallel: String = (0..400)
        .map(|step| {
            let x = f64::from(step) / 4.0;
            format!("M{x} 10L{} 12L{} 12Z", x + 0.2, x + 0.1)
        })
        .collect();
    let crossed = priced(&format!(r#"<path d="{crossing}"/>"#), 1.0, 100).unwrap();
    let side_by_side = priced(&format!(r#"<path d="{parallel}"/>"#), 1.0, 100).unwrap();
    assert!(
        crossed - side_by_side >= 800 * 800 / 4 * time::CROSSING_NANOS,
        "{crossed} {side_by_side}"
    );
}

#[test]
fn segments_map_to_the_device_with_their_pieces() {
    let transform = Transform::from_row(2.0, 0.0, 0.0, 3.0, 1.0, 1.0);
    let line = Piece::new(
        &[Point::from_xy(0.0, 0.0), Point::from_xy(3.0, 4.0)],
        transform,
        true,
    );
    assert_eq!(
        (line.start, line.end),
        (Point::from_xy(1.0, 1.0), Point::from_xy(7.0, 13.0))
    );
    assert!((line.length - 5.0).abs() < 1e-6);
    assert!((line.device - 180.0f32.sqrt()).abs() < 1e-4);
    assert_eq!(
        (line.pieces, line.first, line.curved(), line.lines()),
        (1, true, false, 1)
    );
    let run = line.run(2);
    assert_eq!((run.top, run.bottom, run.left, run.right), (-1, 15, -1, 9));
    let around = Piece::around(Point::from_xy(5.5, 5.5), 1);
    assert_eq!(
        (around.top, around.bottom, around.left, around.right),
        (4, 7, 4, 7)
    );
    let cubic = Piece::new(
        &[
            Point::from_xy(0.0, 0.0),
            Point::from_xy(0.0, 100.0),
            Point::from_xy(100.0, 100.0),
            Point::from_xy(100.0, 0.0),
        ],
        Transform::identity(),
        false,
    );
    assert_eq!((cubic.pieces, cubic.curved()), (3, true));
    assert_eq!(cubic.lines(), whole(300.0f32.sqrt() * 6.0) + 2);
}

#[test]
fn wide_curves_dashes_and_unclosed_fills_are_traced() {
    // A wide curved stroke's sides may loop; its top and bottom may be
    // narrower than a pixel; its dashes' ends lie along it.
    let curve = r#"<path d="M0 50 C0 0 100 0 100 50 S0 100 0 50" fill="none" stroke="red" stroke-width="6"/>"#;
    let dashed = r#"<path d="M0 50 C0 0 100 0 100 50 S0 100 0 50" fill="none" stroke="red" stroke-width="6" stroke-dasharray="5 5"/>"#;
    let plain = priced(curve, 1.0, 100).unwrap();
    assert!(priced(dashed, 1.0, 100).unwrap() > plain);
    // A miter-clip join reaches as far as a miter.
    let clipped = r#"<path d="M0 0 L50 100 L100 0" fill="none" stroke="red" stroke-width="4" stroke-linejoin="miter-clip"/>"#;
    let drawing = tree(clipped);
    let Some(Node::Path(path)) = drawing.root().children().first().cloned() else {
        panic!("no path");
    };
    let nib = Nib::of(path.stroke().unwrap(), Transform::identity());
    assert!(nib.tip > nib.pad && nib.spike > 0);
    assert!(priced(clipped, 1.0, 100).unwrap() > 0);
    // Filling closes each contour, given a close or not: the same edges,
    // two segments fewer to transform.
    let open = r#"<path d="M0 0L10 0L10 10M20 20L30 20L30 30"/>"#;
    let closed = r#"<path d="M0 0L10 0L10 10ZM20 20L30 20L30 30Z"/>"#;
    assert_eq!(
        priced(open, 1.0, 100).map(|nanos| nanos + 2 * time::SEGMENT_NANOS),
        priced(closed, 1.0, 100)
    );
    // A fill without area is not drawn.
    let flat = r#"<path d="M0 10L100 10" stroke="none"/>"#;
    assert_eq!(
        priced(flat, 1.0, 100),
        priced("", 1.0, 100).map(|nanos| nanos + time::NODE_NANOS)
    );
}

#[test]
fn an_feimage_renders_its_content_layers_in_its_own_region() {
    // Layers inside an `feImage` fit windows of its region, whatever the
    // band: they ask nothing of the bands.
    let image = r##"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100" height="100"><feImage xlink:href="#g"/></filter>
        <g id="g" opacity=".5"><rect width="90" height="90"/></g>
        <g filter="url(#f)"><rect width="10" height="10"/></g>"##;
    let plan = planned(image, 1.0).unwrap();
    assert_eq!(plan.windows.rows, 51);
    // Its content's layers are priced with it.
    let plain = image.replace(r#"opacity=".5""#, "");
    assert!(priced(image, 1.0, 100).unwrap() > priced(&plain, 1.0, 100).unwrap());
}

#[test]
fn every_copy_of_an_image_reads_its_raster_once() {
    // A hundred copies, shown and hidden, of one embedded PNG; each walk
    // reads its raster once.
    let mut png = Vec::new();
    image::RgbaImage::new(10, 20)
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let data = super::super::tests::base64(&png);
    let body = format!(
        r##"<defs><image id="i" width="10" height="20" xlink:href="data:image/png;base64,{data}"/></defs>{}{}"##,
        r##"<use xlink:href="#i"/>"##.repeat(50),
        r##"<use xlink:href="#i" visibility="hidden"/>"##.repeat(50),
    );
    // Parsed as the provider parses, which hands every copy the same data.
    let drawing =
        super::super::parse(&document(&body), || super::super::SvgFonts::None.database()).unwrap();
    let mut plan = plan(drawing.root(), Transform::identity(), 100).unwrap();
    assert_eq!(plan.rasters.len(), 1);
    let bands = Bands {
        width: 100,
        rows: 100,
        count: 1,
    };
    plan.time(drawing.root(), Transform::identity(), bands, u64::MAX)
        .unwrap();
    assert_eq!(plan.rasters.len(), 1);
}

#[test]
fn a_dash_offset_may_start_a_contour_partway_through_a_period() {
    let dashed = |offset: &str| {
        let drawing = tree(&format!(
            r#"<path d="M0 0 L9 0" stroke="red" stroke-dasharray="4 6" stroke-dashoffset="{offset}"/>"#
        ));
        let Node::Path(path) = &drawing.root().children()[0] else {
            panic!("a path");
        };
        let stroke = path.stroke().unwrap();
        (
            dashes(path.data(), stroke).unwrap(),
            Nib::of(stroke, Transform::identity()).shifted,
        )
    };
    // Shifted by 2, tiny-skia draws 0 to 2 and 8 to 9 of the line.
    assert_eq!(dashed("2"), (2, true));
    assert_eq!(dashed("0"), (1, false));
    assert_eq!(dashed("-10"), (1, false));
}

#[test]
fn a_lone_band_cuts_a_layer_straddling_its_window() {
    // A band of 10 rows fits layers to rows -20 to 30.
    let lit = Windows {
        whole: vec![(0, 100)],
        ..Windows::default()
    };
    assert!(!lit.spares(10, 1));
    assert!(lit.spares(100, 1));
    // Too many to keep: one band whose window cuts none of their rows.
    let many = Windows {
        too_many: true,
        hull: Some((0, 100)),
        ..Windows::default()
    };
    assert!(!many.spares(10, 1));
    assert!(many.spares(100, 1));
    // Layers that must stay whole need their rows in every band.
    let strict = Windows {
        strict: 50,
        ..Windows::default()
    };
    assert!(!strict.spares(40, 1));
    assert!(strict.spares(50, 3));
}

#[test]
fn turbulence_refuses_a_lattice_with_a_flat_gradient() {
    // Seed 346 makes channel 1's gradient 164 of no length.
    assert!(flat_gradient(346));
    assert!(!flat_gradient(0));
    assert!(!flat_gradient(1));
    assert!(approx_zero(0.0) && approx_zero(f32::from_bits(4)));
    assert!(!approx_zero(f32::from_bits(5)) && !approx_zero(f32::EPSILON / 2.0));
}

#[test]
fn a_dash_of_a_curve_holds_the_edges_of_its_caps_and_its_curve() {
    // Round caps 100 pixels wide: a straight dash of 20 verbs, 16 of them
    // quads, and two more quads along the curve.
    let arch = built(|builder| {
        builder.move_to(0.0, 0.0);
        builder.cubic_to(0.0, 500.0, 500.0, 500.0, 500.0, 0.0);
    });
    let pen = Pen {
        width: 100.0,
        round: true,
    };
    let verbs = stroke::outline(&arch, pen, Place::Exact { res_scale: 1.0 }, u64::MAX).unwrap();
    let (lone, curves) = stroke::dash_verbs(pen, 1.0);
    let per_dash = (lone - curves) * DASH_LINE_BYTES + (curves + 2) * DASH_CURVE_BYTES;
    assert!(per_dash > CURVED_DASH_BYTES);
    let dashes = dashes(
        &arch,
        tree(r#"<path d="M0 0 C0 500 500 500 500 0" fill="none" stroke="red" stroke-width="100" stroke-linecap="round" stroke-dasharray="10 10"/>"#)
            .root()
            .children()
            .iter()
            .find_map(|node| match node {
                Node::Path(path) => path.stroke().cloned(),
                _ => None,
            })
            .as_ref()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        peak(
            r#"<path d="M0 0 C0 500 500 500 500 0" fill="none" stroke="red" stroke-width="100" stroke-linecap="round" stroke-dasharray="10 10"/>"#,
            1.0
        ),
        Ok(Peak::bytes(
            STROKE_BYTES + verbs * RENDER_VERB_BYTES + dashes * per_dash
        ))
    );
}
