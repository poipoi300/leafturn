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
    // Unbounded, a covering region at most four boxes across.
    assert_eq!(fit(default, Boxed::Unbounded), Ok(None));
    assert_eq!(
        fit(rect(-2.0, -2.0, 5.0, 5.0), Boxed::Unbounded),
        Err(too_big())
    );
    assert_eq!(fit(default, Boxed::Empty), Ok(None));
}
