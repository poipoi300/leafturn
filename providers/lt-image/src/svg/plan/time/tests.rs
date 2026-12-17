use std::sync::Arc;

use resvg::usvg::{Node, Options, Tree};

use super::*;

const BANDS: Bands = Bands {
    width: 100,
    rows: 10,
    count: 5,
};

/// The kinds of the primitives of the filter on the first group of a
/// document drawing `primitives`.
fn kinds(primitives: &str) -> Vec<filter::Kind> {
    let text = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><filter id="f">{primitives}</filter><g filter="url(#f)"><rect width="10" height="10"/></g></svg>"#
    );
    let tree = Tree::from_str(&text, &Options::default()).unwrap();
    let Some(Node::Group(group)) = tree.root().children().first() else {
        panic!("no group");
    };
    group.filters()[0]
        .primitives()
        .iter()
        .map(|primitive| primitive.kind().clone())
        .collect()
}

fn line(from: (f32, f32), to: (f32, f32)) -> Run {
    Run::line(Point::from_xy(from.0, from.1), Point::from_xy(to.0, to.1))
}

#[test]
fn bands_count_the_tops_strictly_between_two_rows() {
    assert_eq!(BANDS.tops_between(-1, 50), 5);
    assert_eq!(BANDS.tops_between(0, 50), 4);
    assert_eq!(BANDS.tops_between(15, 31), 2);
    assert_eq!(BANDS.tops_between(15, 20), 0);
    assert_eq!(BANDS.tops_between(-100, -20), 0);
    assert_eq!(BANDS.tops_between(45, 1000), 0);
    assert_eq!(BANDS.height(), 50);
    assert_eq!(BANDS.window(), 50);
    assert_eq!(span(3, 1), 0);
    assert_eq!(span(-2, 3), 5);
}

#[test]
fn passes_count_the_rows_columns_and_renders_each_draws() {
    let banded = Pass::banded(BANDS);
    assert_eq!(
        banded,
        Pass {
            renders: 5,
            depth: 0,
            whole: None,
            cols: 100,
            window: None
        }
    );
    // Straight in the bands, each row of the target is drawn once.
    assert_eq!(banded.rows(BANDS, -10, 60), 50);
    assert_eq!(banded.cols(BANDS, -10, 160), 100);
    assert_eq!(banded.draws(BANDS, 12, 18), 1);
    assert_eq!(banded.draws(BANDS, 8, 12), 2);
    assert_eq!(banded.times(), 1);
    // A layer is processed by the bands whose windows reach it: at most
    // three bands below and two above, for a top-level layer.
    assert_eq!(banded.layer_renders(BANDS, 40, 45), 3);
    assert_eq!(banded.layer_renders(BANDS, 0, 5), 3);
    assert_eq!(banded.layer_renders(BANDS, 0, 50), 5);
    // One layer deep, a row is drawn by at most five bands.
    let inside = banded.inside(3, 40);
    assert_eq!(
        inside,
        Pass {
            renders: 3,
            depth: 1,
            whole: None,
            cols: 40,
            window: None
        }
    );
    assert_eq!(inside.rows(BANDS, 0, 100), 3 * 50);
    assert_eq!(inside.rows(BANDS, 0, 4), 3 * 4);
    assert_eq!(banded.inside(9, 40).rows(BANDS, 0, 4), 5 * 4);
    assert_eq!(inside.cols(BANDS, -1000, 1000), 500);
    assert_eq!(inside.draws(BANDS, 0, 10), 3);
    assert_eq!(inside.times(), 3);
    assert_eq!(banded.inside(9, 40).times(), 5);
    // A pixmap rendered whole, a pattern's tile, `renders` times.
    let whole = Pass::whole(7, (30, 20));
    assert_eq!(whole.rows(BANDS, -5, 50), 7 * 20);
    assert_eq!(whole.cols(BANDS, 10, 50), 20);
    assert_eq!(whole.layer_renders(BANDS, 0, 10), 7);
    assert_eq!(whole.draws(BANDS, 0, 10), 7);
    assert_eq!(whole.times(), 7);
    let deeper = whole.inside(7, 30);
    assert_eq!(deeper.rows(BANDS, 0, 100), 7 * 50);
    assert_eq!(deeper.cols(BANDS, 0, 1000), 500);
}

#[test]
fn primitives_cost_by_kind_and_the_blur_resvg_runs() {
    let cost = |primitives: &str, scale: f32| {
        kinds(primitives)
            .iter()
            .map(|kind| primitive_nanos(kind, (100, 100), (scale, scale)))
            .collect::<Vec<_>>()
    };
    assert_eq!(cost("<feFlood/>", 1.0), vec![PRIMITIVE_NANOS]);
    assert_eq!(
        cost(r#"<feGaussianBlur stdDeviation="1"/>"#, 1.0),
        vec![IIR_BLUR_NANOS]
    );
    assert_eq!(
        cost(r#"<feGaussianBlur stdDeviation="1"/>"#, 2.0),
        vec![BOX_BLUR_NANOS]
    );
    assert_eq!(
        cost(r#"<feGaussianBlur stdDeviation="0 3"/>"#, 1.0),
        vec![BOX_BLUR_NANOS]
    );
    assert_eq!(cost(r#"<feGaussianBlur stdDeviation="0"/>"#, 1.0), vec![0]);
    assert_eq!(
        cost(r#"<feDropShadow stdDeviation="3"/>"#, 1.0),
        vec![PRIMITIVE_NANOS + BOX_BLUR_NANOS]
    );
    let inputs = r#"<feMergeNode/>"#.repeat(7);
    assert_eq!(
        cost(&format!("<feMerge>{inputs}</feMerge>"), 1.0),
        vec![PRIMITIVE_NANOS + 7 * MERGE_NANOS]
    );
    assert_eq!(
        cost(r#"<feTurbulence numOctaves="4"/>"#, 1.0),
        vec![PRIMITIVE_NANOS + 4 * OCTAVE_NANOS]
    );
    // A window of twice the device radius, at most the region.
    assert_eq!(
        cost(r#"<feMorphology radius="2 1e9"/>"#, 1.5),
        vec![PRIMITIVE_NANOS + 6 * 100 * WINDOW_NANOS]
    );
    let kernel = ["1"; 9].join(" ");
    assert_eq!(
        cost(
            &format!(r#"<feConvolveMatrix order="3" kernelMatrix="{kernel}"/>"#),
            1.0
        ),
        vec![PRIMITIVE_NANOS + 9 * KERNEL_NANOS]
    );
}

#[test]
fn rasters_decode_at_their_format_s_cost_and_each_jpeg_scan() {
    let data = |bytes: &[u8]| Arc::new(bytes.to_vec());
    let pixels = 1000;
    assert_eq!(
        decode_nanos(&ImageKind::PNG(data(b"")), pixels, 0),
        IMAGE_NANOS + pixels * PNG_NANOS
    );
    assert_eq!(
        decode_nanos(&ImageKind::GIF(data(b"")), pixels, 0),
        IMAGE_NANOS + pixels * GIF_NANOS
    );
    assert_eq!(
        decode_nanos(&ImageKind::WEBP(data(b"")), pixels, 0),
        IMAGE_NANOS + pixels * WEBP_NANOS
    );
    // A sequential JPEG has one scan; a progressive one each marker's.
    assert_eq!(
        decode_nanos(&ImageKind::JPEG(data(b"\xff\xd8\xff\xda")), pixels, 0),
        IMAGE_NANOS + pixels * (JPEG_NANOS + SCAN_NANOS)
    );
    let progressive = b"\xff\xda".repeat(10);
    assert_eq!(scans(&progressive), 10);
    assert_eq!(scans(b""), 1);
    assert_eq!(scans(&b"\xff\xda".repeat(500)), MAX_SCANS);
    let tree = Tree::from_str(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>"#,
        &Options::default(),
    )
    .unwrap();
    assert_eq!(decode_nanos(&ImageKind::SVG(tree), pixels, 0), IMAGE_NANOS);
    // What a codec builds besides pixels takes time to write.
    assert_eq!(
        decode_nanos(&ImageKind::WEBP(data(b"")), pixels, 3000),
        IMAGE_NANOS + pixels * WEBP_NANOS + 3000 / BUILT_BYTES_PER_NANO
    );
}

#[test]
fn gradients_search_their_stops() {
    assert_eq!(gradient_nanos(2), GRADIENT_NANOS);
    assert_eq!(gradient_nanos(4096), GRADIENT_NANOS + 4096 / STOPS_PER_NANO);
    assert_eq!(pieces(2), 1);
    assert_eq!(pieces(4), 3);
    assert_eq!(pieces(0), 1);
}

#[test]
fn inversions_are_the_pairs_out_of_order() {
    let count = |values: &[f32]| {
        let mut values = values.to_vec();
        let mut scratch = Vec::new();
        let pairs = inversions(&mut values, &mut scratch);
        assert!(values.windows(2).all(|pair| pair[0] <= pair[1]));
        pairs
    };
    assert_eq!(count(&[]), 0);
    assert_eq!(count(&[1.0]), 0);
    assert_eq!(count(&[1.0, 2.0, 3.0]), 0);
    assert_eq!(count(&[3.0, 2.0, 1.0]), 3);
    // Ties count: lines meeting at a strip's edge cross there.
    assert_eq!(count(&[2.0, 1.0, 1.0, 3.0, 0.0]), 7);
    assert_eq!(count(&[1.0, 1.0, 1.0]), 3);
    let reversed: Vec<f32> = (0..1000).rev().map(|value| value as f32).collect();
    assert_eq!(count(&reversed), 1000 * 999 / 2);
}

#[test]
fn kept_runs_find_a_line_s_column_and_a_cluster_s_share() {
    let line = Kept {
        top: 0.0,
        bottom: 10.0,
        first: 0.0,
        last: 20.0,
        count: 1,
        held: 1,
        line: true,
    };
    assert!((line.at(5.0) - 10.0).abs() < 1e-6);
    assert!((line.at(-5.0)).abs() < 1e-6);
    let flat = Kept {
        bottom: 0.0,
        ..line
    };
    assert!((flat.at(3.0)).abs() < 1e-6);
    let cluster = Kept {
        top: 0.0,
        bottom: 100.0,
        first: 0.0,
        last: 5.0,
        count: 1000,
        held: 3,
        line: false,
    };
    assert_eq!(cluster.within(0.0, 10.0), 100 + 3);
    assert_eq!(cluster.within(-50.0, 500.0), 1000);
    assert_eq!(
        Kept {
            bottom: 0.0,
            ..cluster
        }
        .within(0.0, 1.0),
        1000
    );
    // A straight edge crosses its rows once, ends ordered top first.
    let run = line_run();
    assert_eq!((run.top, run.bottom, run.left, run.right), (2, 9, 1, 6));
    assert_eq!(
        run.line,
        Some((Point::from_xy(5.5, 2.5), Point::from_xy(1.5, 8.5)))
    );
}

fn line_run() -> Run {
    line((1.5, 8.5), (5.5, 2.5))
}

/// Edges begun over the box of the 100 by 100 target drawn in `BANDS`,
/// for `segments` segments.
fn edges(segments: u64) -> Edges {
    let mut edges = Edges::default();
    edges.begin((0, 50), (0, 100), segments, Pass::banded(BANDS), BANDS);
    edges
}

#[test]
fn edges_cost_their_rows_and_the_runs_of_sub_pixel_spans() {
    let mut walked = edges(1);
    walked.push(line((10.0, 0.0), (10.0, 20.0)));
    assert_eq!(walked.nanos(), 20 * EDGE_NANOS);
    // Rows past the bands' bottom are never drawn.
    let mut below = edges(1);
    below.push(line((10.0, 40.0), (10.0, 90.0)));
    assert_eq!(below.nanos(), 10 * EDGE_NANOS);
    // Nothing is added for a run without rows.
    let mut empty = edges(1);
    empty.push(Run {
        top: 5,
        bottom: 5,
        ..line((0.0, 0.0), (1.0, 1.0))
    });
    assert_eq!(empty.nanos(), 0);
    // A row of sub-pixel spans searches every edge before each.
    let mut thin = edges(1000);
    thin.push(Run {
        top: 0,
        bottom: 10,
        left: 0,
        right: 100,
        walked: 30,
        thin: 30,
        held: 0,
        count: 30,
        line: None,
    });
    assert_eq!(
        thin.nanos(),
        30 * 10 * EDGE_NANOS + 30 * 30 * 10 * RUN_NANOS
    );
    // The search goes no further than the row's pixels.
    let mut dense = edges(1);
    dense.push(Run {
        top: 0,
        bottom: 1,
        left: 0,
        right: 100,
        walked: 300,
        thin: 300,
        held: 0,
        count: 300,
        line: None,
    });
    let (cell_rows, cell_cols) = dense.cell();
    assert!(cell_rows >= 1.0 && cell_cols >= 1.0);
    let rows = u64::try_from(dense.cell_rows).unwrap();
    assert_eq!(
        dense.nanos(),
        300 * EDGE_NANOS + 300 * 100 * rows * RUN_NANOS
    );
}

#[test]
fn edges_that_may_cross_cost_a_move_a_pair() {
    // Two lines crossing in the same cells: a pair at most.
    let mut two = edges(2);
    two.push(line((0.0, 0.0), (20.0, 20.0)));
    two.push(line((20.0, 0.0), (0.0, 20.0)));
    let rows = 2 * 20 * EDGE_NANOS;
    let pairs = two.nanos() - rows;
    assert!(pairs >= CROSSING_NANOS, "{pairs}");
    assert!(pairs <= 2 * 2 / 2 * CROSSING_NANOS);
    // Thousands of lines crossing within a few rows: past the cells'
    // bound, each pair spanning a strip is counted where it crosses.
    let crossing = |count: usize, crossed: bool| {
        let mut edges = edges(count as u64);
        for index in 0..count {
            #[expect(clippy::cast_precision_loss, reason = "a small test count")]
            let x = index as f32 * 10.0 / count as f32;
            let end = if crossed { 10.0 - x } else { x + 0.5 };
            edges.push(line((x, 0.0), (end, 2.0)));
        }
        edges.nanos()
    };
    let rows = 4000 * 2 * EDGE_NANOS;
    let crossed = crossing(4000, true) - rows;
    let pairs = 4000 * 3999 / 2;
    assert!(crossed >= pairs * CROSSING_NANOS, "{crossed}");
    // Lines side by side never cross: the count drops them.
    let parallel = crossing(4000, false) - rows;
    assert!(parallel < crossed / 100, "{parallel} {crossed}");
}

#[test]
fn partial_edges_count_only_the_edges_beside_them() {
    // Short lines crossing one another within ten columns, inside the
    // strips rather than spanning them.
    const COUNT: u64 = 1500;
    let crossing = |edges: &mut Edges| {
        for index in 0..COUNT {
            #[expect(clippy::cast_precision_loss, reason = "a small test count")]
            let x = index as f32 * 0.005;
            edges.push(line((x, 0.5), (10.0 - x, 1.5)));
        }
    };
    let mut alone = edges(2 * COUNT);
    crossing(&mut alone);
    let alone = alone.nanos();
    assert!(alone >= COUNT * (COUNT - 1) / 2 * CROSSING_NANOS, "{alone}");
    // Lines spanning the strips far to the right, side by side, add their
    // rows and no pairs: none overlaps the short lines' columns. Both
    // strips count the short lines' pairs once each.
    let mut both = edges(2 * COUNT);
    crossing(&mut both);
    for index in 0..COUNT {
        #[expect(clippy::cast_precision_loss, reason = "a small test count")]
        let x = 50.0 + index as f32 * 0.005;
        both.push(line((x, 0.0), (x, 2.0)));
    }
    let both = both.nanos();
    let rows = 2 * COUNT * 2 * EDGE_NANOS;
    let own = 2 * (COUNT * COUNT - COUNT) / 2 * CROSSING_NANOS;
    assert_eq!(both, rows + own);
}

#[test]
fn crossings_are_counted_only_while_few_enough_runs_are_kept() {
    // Past the most runs kept, only the cells' bound holds.
    let mut many = edges(1 << 20);
    for index in 0..=MAX_KEPT {
        #[expect(clippy::cast_precision_loss, reason = "a test count below 2^24")]
        let x = (index % 100) as f32;
        many.push(line((x, 0.0), (x, 2.0)));
    }
    assert!(!many.keeping);
    assert!(many.kept.is_empty());
    let nanos = many.nanos();
    let count = (MAX_KEPT + 1) as u64;
    assert!(nanos > count * count / 4 * CROSSING_NANOS / 100, "{nanos}");
    // Past the walk's budget for counting, a path keeps the cells' bound.
    let side_by_side = |edges: &mut Edges| {
        for index in 0..4000 {
            #[expect(clippy::cast_precision_loss, reason = "a small test count")]
            let x = index as f32 * 0.0002;
            edges.push(line((x, 0.0), (x + 0.01, 2.0)));
        }
    };
    let mut spent = edges(4000);
    spent.counted = MAX_WALK_COUNTED;
    side_by_side(&mut spent);
    let coarse = spent.nanos();
    let mut fresh = edges(4000);
    side_by_side(&mut fresh);
    assert!(fresh.nanos() < coarse);
    assert!(fresh.counted > 0);
}

#[test]
fn clusters_and_undrawn_strips_count_in_the_crossing_count() {
    // Clusters of curve edges overlapping crossing lines past the cells'
    // bound: each pairs with every edge its columns overlap; rows below
    // the bands count nothing.
    let mut edges = edges(4000);
    for index in 0..2000 {
        #[expect(clippy::cast_precision_loss, reason = "a small test count")]
        let x = index as f32 * 0.005;
        edges.push(line((x, 40.0), (10.0 - x, 90.0)));
    }
    for _ in 0..100 {
        edges.push(Run {
            top: 40,
            bottom: 90,
            left: 0,
            right: 10,
            walked: 2,
            thin: 2,
            held: 2,
            count: 2,
            line: None,
        });
    }
    let nanos = edges.nanos();
    // The lines cross where their order changes, at row 65, below the
    // bands' 50 rows; the clusters still pair with them above it.
    assert!(nanos > 2000 * 10 * EDGE_NANOS, "{nanos}");
    assert!(nanos < 2000 * 1999 / 2 * CROSSING_NANOS, "{nanos}");
}
