use super::*;

fn bounds(x: f32, y: f32, width: f32, height: f32) -> Boxed {
    Boxed::Exact(rect(x, y, width, height))
}

#[test]
fn an_exact_box_takes_the_region_usvg_builds() {
    // usvg's default region around a 10 pixel square.
    assert_eq!(
        fit(rect(-0.1, -0.1, 1.2, 1.2), bounds(0.0, 0.0, 10.0, 10.0)),
        Ok(Some(rect(-1.0, -1.0, 12.0, 12.0)))
    );
    // A thousandth of a pixel added to a million, and a product past
    // `f32`.
    for (region, object) in [
        (rect(-0.1, -0.1, 0.001, 1.2), bounds(1e6, 0.0, 1.0, 1.0)),
        (rect(-0.1, -0.1, 3e38, 1.2), bounds(0.0, 0.0, 10.0, 10.0)),
    ] {
        assert_eq!(fit(region, object), Err(too_big()));
    }
}

#[test]
fn a_bounded_box_admits_only_regions_covering_it_within_f32() {
    let default = rect(-0.1, -0.1, 1.2, 1.2);
    assert_eq!(fit(default, Boxed::Within(1e30)), Ok(None));
    assert_eq!(fit(default, Boxed::Within(1e38)), Err(too_big()));
    // Starting within the box, or ending before its far side.
    assert_eq!(
        fit(rect(0.1, 0.0, 1.0, 1.0), Boxed::Within(1.0)),
        Err(too_big())
    );
    assert_eq!(
        fit(rect(0.0, 0.0, 0.5, 1.0), Boxed::Within(1.0)),
        Err(too_big())
    );
    // A box the survey does not bound admits none.
    assert_eq!(fit(default, Boxed::Unbounded), Err(too_big()));
    assert_eq!(fit(default, Boxed::Empty), Ok(None));
}

#[test]
fn a_tile_around_a_bounded_box_is_admitted_where_no_narrow_box_absorbs_it() {
    let tile = rect(0.0, 0.0, 0.1, 0.1);
    // A tenth of a box within 1,000 units: a box of 2^-7 units still holds
    // it.
    assert_eq!(fit_tile(tile, Boxed::Within(1_000.0)), Ok(()));
    // Within 10^4 it may not, nor past `f32`.
    assert_eq!(fit_tile(tile, Boxed::Within(10_000.0)), Err(too_big()));
    assert_eq!(
        fit_tile(rect(0.0, 0.0, 3e38, 1.0), Boxed::Within(10.0)),
        Err(too_big())
    );
    // A tile covering the box, however far.
    assert_eq!(
        fit_tile(rect(0.0, 0.0, 1.0, 1.0), Boxed::Within(1e30)),
        Ok(())
    );
    // An exact box takes the tile usvg builds.
    assert_eq!(
        fit_tile(rect(0.0, 0.0, 1e-3, 1.0), bounds(1e6, 0.0, 1.0, 1.0)),
        Err(too_big())
    );
    assert_eq!(fit_tile(tile, Boxed::Unbounded), Err(too_big()));
}
