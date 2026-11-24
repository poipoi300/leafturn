//! Source-derived frame cases from NeeView 46.3.

use std::num::NonZeroUsize;

use lt_core::{
    book_setting::{BookSetting, PageMode, ReadOrder},
    geom::Rect,
    reading::Turn,
    spread::{FrameAnchor, FrameConfig, Half, PageFrame, PagePortion, TurnUnit, fit_frame},
};

const PORTRAIT: (u32, u32) = (400, 600);
const LANDSCAPE: (u32, u32) = (800, 600);

fn count(dimensions: &[Option<(u32, u32)>]) -> NonZeroUsize {
    dimensions.len().try_into().unwrap()
}

fn resolve(
    dimensions: &[Option<(u32, u32)>],
    book: &BookSetting,
    anchor: FrameAnchor,
) -> PageFrame {
    PageFrame::resolve(
        anchor,
        count(dimensions),
        book,
        FrameConfig::default(),
        |i| dimensions[i],
    )
    .unwrap()
}

fn facing() -> BookSetting {
    BookSetting {
        page_mode: PageMode::WidePage,
        ..BookSetting::default()
    }
}

fn indices(frame: PageFrame, order: ReadOrder) -> Vec<usize> {
    frame.placements(order).map(|page| page.index).collect()
}

fn walk(dimensions: &[Option<(u32, u32)>], book: &BookSetting, turn: Turn) -> Vec<(usize, usize)> {
    let start = match turn {
        Turn::Next => 0,
        Turn::Previous => dimensions.len() - 1,
    };
    let mut frames = Vec::new();
    let mut anchor = Some(FrameAnchor::from_edge(start, turn));
    while let Some(position) = anchor {
        let frame = resolve(dimensions, book, position);
        frames.push((frame.first(), frame.last()));
        anchor = frame.step(turn, TurnUnit::Frame, count(dimensions));
    }
    frames
}

#[test]
fn reading_defaults_show_one_whole_page_in_right_to_left_order() {
    let book = BookSetting::default();
    assert_eq!(book.page_mode, PageMode::SinglePage);
    assert_eq!(book.read_order, ReadOrder::RightToLeft);
    assert!(!book.divide_page);
    assert!(!book.single_first_page);
    assert!(!book.single_last_page);
    assert!(book.wide_page);
    let config = FrameConfig::default();
    assert_eq!(config.wide_ratio, 1.0);
    assert_eq!(config.divide_rate, 0.5);
    assert_eq!(TurnUnit::default(), TurnUnit::Frame);
    let dimensions = [Some(LANDSCAPE), Some(PORTRAIT)];
    let frame = resolve(&dimensions, &book, FrameAnchor::at(0));
    let placement = frame.placements(book.read_order).next().unwrap();
    assert_eq!(placement.portion, PagePortion::Whole);
    assert_eq!(
        placement.portion.source_rect(801, 600, config),
        Rect::from_size(801.0, 600.0)
    );
    assert_eq!(
        frame.step(Turn::Previous, TurnUnit::Frame, count(&dimensions)),
        None
    );
    assert_eq!(
        PageFrame::resolve(FrameAnchor::at(2), count(&dimensions), &book, config, |i| {
            dimensions[i]
        }),
        None
    );
}

#[test]
fn even_spreads_reverse_physical_sides_without_changing_book_order() {
    let dimensions = [Some(PORTRAIT); 4];
    let book = facing();
    let first = resolve(&dimensions, &book, FrameAnchor::at(0));
    assert_eq!(indices(first, ReadOrder::RightToLeft), [1, 0]);
    assert_eq!(indices(first, ReadOrder::LeftToRight), [0, 1]);
    assert_eq!(walk(&dimensions, &book, Turn::Next), [(0, 1), (2, 3)]);
    assert_eq!(walk(&dimensions, &book, Turn::Previous), [(2, 3), (0, 1)]);
}

#[test]
fn odd_spreads_leave_the_unpaired_page_at_the_departure_direction_end() {
    let dimensions = [Some(PORTRAIT); 5];
    let book = facing();
    assert_eq!(
        walk(&dimensions, &book, Turn::Next),
        [(0, 1), (2, 3), (4, 4)]
    );
    assert_eq!(
        walk(&dimensions, &book, Turn::Previous),
        [(3, 4), (1, 2), (0, 0)]
    );
    assert_eq!(walk(&dimensions[..1], &book, Turn::Next), [(0, 0)]);
}

#[test]
fn cover_alone_restarts_the_facing_pairs_after_the_first_page() {
    let book = BookSetting {
        single_first_page: true,
        ..facing()
    };
    let dimensions = [Some(PORTRAIT); 5];
    assert_eq!(
        walk(&dimensions, &book, Turn::Next),
        [(0, 0), (1, 2), (3, 4)]
    );
    assert_eq!(
        walk(&dimensions, &book, Turn::Previous),
        [(3, 4), (1, 2), (0, 0)]
    );
    assert_eq!(
        walk(&dimensions[..4], &book, Turn::Next),
        [(0, 0), (1, 2), (3, 3)]
    );
}

#[test]
fn last_page_alone_prevents_pairing_from_either_side() {
    let book = BookSetting {
        single_last_page: true,
        ..facing()
    };
    let dimensions = [Some(PORTRAIT); 5];
    assert_eq!(
        walk(&dimensions, &book, Turn::Next),
        [(0, 1), (2, 3), (4, 4)]
    );
    assert_eq!(
        walk(&dimensions, &book, Turn::Previous),
        [(4, 4), (2, 3), (0, 1)]
    );
    assert_eq!(
        walk(&dimensions[..4], &book, Turn::Next),
        [(0, 1), (2, 2), (3, 3)]
    );
    assert_eq!(
        walk(&dimensions[..4], &book, Turn::Previous),
        [(3, 3), (1, 2), (0, 0)]
    );
}

#[test]
fn a_wide_insert_breaks_pairing_only_when_wide_pages_count_as_two() {
    let mut dimensions = [Some(PORTRAIT); 6];
    dimensions[3] = Some(LANDSCAPE);
    let book = BookSetting {
        divide_page: true,
        ..facing()
    };
    assert_eq!(
        walk(&dimensions, &book, Turn::Next),
        [(0, 1), (2, 2), (3, 3), (4, 5)]
    );
    assert_eq!(
        walk(&dimensions, &book, Turn::Previous),
        [(4, 5), (3, 3), (1, 2), (0, 0)]
    );
    assert_eq!(
        resolve(&dimensions, &book, FrameAnchor::at(3))
            .placements(book.read_order)
            .next()
            .unwrap()
            .portion,
        PagePortion::Whole
    );
    assert_eq!(
        walk(
            &dimensions,
            &BookSetting {
                wide_page: false,
                ..book
            },
            Turn::Next
        ),
        [(0, 1), (2, 3), (4, 5)]
    );
}

#[test]
fn wide_threshold_is_strict_and_late_dimensions_keep_the_anchor() {
    let book = facing();
    let anchor = FrameAnchor::at(1);
    let dimensions = [Some(PORTRAIT), Some((600, 600)), None];
    let frame = resolve(&dimensions, &book, anchor);
    assert_eq!((frame.first(), frame.last()), (1, 1));
    let mut dimensions = dimensions;
    dimensions[2] = Some(PORTRAIT);
    let frame = resolve(&dimensions, &book, anchor);
    assert_eq!((frame.first(), frame.last()), (1, 2));
    dimensions[1] = Some(LANDSCAPE);
    let frame = PageFrame::resolve(
        anchor,
        count(&dimensions),
        &book,
        FrameConfig {
            wide_ratio: 1.5,
            ..FrameConfig::default()
        },
        |i| dimensions[i],
    )
    .unwrap();
    assert_eq!((frame.first(), frame.last()), (1, 2));
}

#[test]
fn one_page_commands_shift_the_approached_edge_of_a_spread() {
    let dimensions = [Some(PORTRAIT); 6];
    let book = facing();
    let current = resolve(&dimensions, &book, FrameAnchor::at(2));
    for (turn, unit, expected) in [
        (Turn::Next, TurnUnit::Frame, (4, 5)),
        (Turn::Previous, TurnUnit::Frame, (0, 1)),
        (Turn::Next, TurnUnit::Page, (3, 4)),
        (Turn::Previous, TurnUnit::Page, (1, 2)),
    ] {
        let anchor = current.step(turn, unit, count(&dimensions)).unwrap();
        let target = resolve(&dimensions, &book, anchor);
        assert_eq!((target.first(), target.last()), expected);
    }
    let last = resolve(&dimensions, &book, FrameAnchor::at(4));
    assert_eq!(
        last.step(Turn::Next, TurnUnit::Frame, count(&dimensions)),
        None
    );
    let end = last
        .step(Turn::Next, TurnUnit::Page, count(&dimensions))
        .unwrap();
    let end = resolve(&dimensions, &book, end);
    assert_eq!((end.first(), end.last()), (5, 5));
    let first = resolve(&dimensions, &book, FrameAnchor::at(0));
    let start = first
        .step(Turn::Previous, TurnUnit::Page, count(&dimensions))
        .unwrap();
    let start = resolve(&dimensions, &book, start);
    assert_eq!((start.first(), start.last()), (0, 0));
}

#[test]
fn divided_pages_keep_two_halves_and_backtracking_visits_them_in_reverse() {
    let dimensions = [Some(PORTRAIT), Some(LANDSCAPE), Some(PORTRAIT)];
    let book = BookSetting {
        divide_page: true,
        ..BookSetting::default()
    };
    for (order, first_side, second_side) in [
        (
            ReadOrder::RightToLeft,
            PagePortion::Right,
            PagePortion::Left,
        ),
        (
            ReadOrder::LeftToRight,
            PagePortion::Left,
            PagePortion::Right,
        ),
    ] {
        let mut book = book.clone();
        book.read_order = order;
        let mut frame = resolve(&dimensions, &book, FrameAnchor::at(0));
        for (turn, unit, index, side) in [
            (Turn::Next, TurnUnit::Frame, 1, first_side),
            (Turn::Next, TurnUnit::Page, 1, second_side),
            (Turn::Previous, TurnUnit::Frame, 1, first_side),
            (Turn::Next, TurnUnit::Frame, 1, second_side),
            (Turn::Next, TurnUnit::Frame, 2, PagePortion::Whole),
            (Turn::Previous, TurnUnit::Frame, 1, second_side),
            (Turn::Previous, TurnUnit::Page, 1, first_side),
            (Turn::Previous, TurnUnit::Frame, 0, PagePortion::Whole),
        ] {
            let anchor = frame.step(turn, unit, count(&dimensions)).unwrap();
            assert_eq!(anchor.index(), index);
            frame = resolve(&dimensions, &book, anchor);
            let placement = frame.placements(order).next().unwrap();
            assert_eq!((placement.index, placement.portion), (index, side));
        }
    }
}

#[test]
fn a_remembered_half_returns_to_the_same_physical_side_in_either_reading_order() {
    let dimensions = [Some(PORTRAIT), Some(LANDSCAPE), Some(PORTRAIT)];
    for (saved_order, resumed_order) in [
        (ReadOrder::RightToLeft, ReadOrder::RightToLeft),
        (ReadOrder::LeftToRight, ReadOrder::LeftToRight),
        (ReadOrder::RightToLeft, ReadOrder::LeftToRight),
    ] {
        for turn in [Turn::Next, Turn::Previous] {
            let divide = |read_order| BookSetting {
                divide_page: true,
                read_order,
                ..BookSetting::default()
            };
            let shown = resolve(
                &dimensions,
                &divide(saved_order),
                FrameAnchor::from_edge(1, turn),
            );
            let (index, half) = shown.remembered(saved_order);
            let side = shown.placements(saved_order).next().unwrap().portion;
            assert_eq!((index, half), (1, side.half()));
            let resumed = resolve(
                &dimensions,
                &divide(resumed_order),
                FrameAnchor::resume(index, half, resumed_order),
            );
            assert_eq!(
                resumed.placements(resumed_order).next().unwrap().portion,
                side,
                "{saved_order:?} to {resumed_order:?} after {turn:?}"
            );
        }
    }
    // A whole page, a wide page that no longer divides and a facing pair
    // carry no half, so a stored half cannot move them.
    let (index, half) = resolve(&dimensions, &BookSetting::default(), FrameAnchor::at(0))
        .remembered(ReadOrder::RightToLeft);
    assert_eq!((index, half), (0, None));
    let undivided = resolve(
        &dimensions,
        &BookSetting::default(),
        FrameAnchor::resume(1, Some(Half::Left), ReadOrder::RightToLeft),
    );
    assert_eq!(
        undivided
            .placements(ReadOrder::RightToLeft)
            .next()
            .unwrap()
            .portion,
        PagePortion::Whole
    );
    let pair = resolve(
        &dimensions,
        &BookSetting {
            wide_page: false,
            ..facing()
        },
        FrameAnchor::at(1),
    );
    assert_eq!(pair.remembered(ReadOrder::RightToLeft), (1, None));
}

#[test]
fn changing_page_mode_starts_at_the_lowest_visible_ordinal() {
    let dimensions = [Some(PORTRAIT), Some(LANDSCAPE), Some(PORTRAIT)];
    let single = BookSetting {
        divide_page: true,
        ..BookSetting::default()
    };
    let last_half = resolve(
        &dimensions,
        &single,
        FrameAnchor::from_edge(1, Turn::Previous),
    );
    let spread = resolve(
        &dimensions,
        &BookSetting {
            wide_page: false,
            ..facing()
        },
        last_half.restart(),
    );
    assert_eq!((spread.first(), spread.last()), (1, 2));
    let first_half = resolve(&dimensions, &single, spread.restart());
    assert_eq!(
        first_half
            .placements(single.read_order)
            .next()
            .unwrap()
            .portion,
        PagePortion::Right
    );
}

#[test]
fn each_divided_portion_is_measured_from_its_outer_edge() {
    let config = FrameConfig::default();
    assert_eq!(
        PagePortion::Left.source_rect(801, 600, config),
        Rect::from_size(400.5, 600.0)
    );
    assert_eq!(
        PagePortion::Right.source_rect(801, 600, config),
        Rect::new(400.5, 0.0, 801.0, 600.0)
    );
    let config = FrameConfig {
        divide_rate: 0.75,
        ..config
    };
    assert_eq!(
        PagePortion::Right.source_rect(800, 600, config),
        Rect::new(200.0, 0.0, 800.0, 600.0)
    );
}

#[test]
fn facing_pages_share_height_and_fit_as_a_single_frame() {
    let left = Rect::from_size(100.0, 200.0);
    let right = Rect::from_size(300.0, 400.0);
    let (left_fit, right_fit) = fit_frame(left, Some(right), Rect::new(10.0, 20.0, 260.0, 320.0));
    let right_fit = right_fit.unwrap();
    assert_eq!(left_fit.destination, Rect::new(10.0, 70.0, 110.0, 270.0));
    assert_eq!(right_fit.destination, Rect::new(109.0, 70.0, 259.0, 270.0));
    assert_eq!(left_fit.scale, 1.0);
    assert_eq!(right_fit.scale, 0.5);
    let (single, second) = fit_frame(left, None, Rect::from_size(300.0, 400.0));
    assert_eq!(single.destination, Rect::new(50.0, 0.0, 250.0, 400.0));
    assert_eq!(single.scale, 2.0);
    assert!(second.is_none());
}

#[test]
fn remapping_an_occurrence_preserves_its_divided_half() {
    let book = BookSetting {
        divide_page: true,
        ..BookSetting::default()
    };
    let count = NonZeroUsize::new(4).unwrap();
    let approached = FrameAnchor::from_edge(0, Turn::Previous);
    let resolve = |anchor| {
        PageFrame::resolve(anchor, count, &book, FrameConfig::default(), |_| {
            Some((800, 400))
        })
        .unwrap()
    };
    let first = resolve(approached)
        .placements(book.read_order)
        .next()
        .unwrap();
    let mapped = resolve(approached.with_index(2))
        .placements(book.read_order)
        .next()
        .unwrap();
    assert_eq!(mapped.index, 2);
    assert_eq!(mapped.portion, first.portion);
    assert_ne!(
        mapped.portion,
        resolve(FrameAnchor::at(2))
            .placements(book.read_order)
            .next()
            .unwrap()
            .portion
    );
}
