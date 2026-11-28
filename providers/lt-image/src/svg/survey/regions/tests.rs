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
fn a_tile_around_a_bounded_box_needs_a_box_bounded_from_below() {
    let tile = rect(0.0, 0.0, 0.1, 0.1);
    // A box of unknown size within 10 may be narrow enough that its
    // position absorbs a tenth of it.
    assert_eq!(fit_tile(tile, Boxed::Within(10.0), None), Err(too_big()));
    // At least 5 units, it holds a tile of half a unit beside 10.
    assert_eq!(
        fit_tile(tile, Boxed::Within(10.0), Some((5.0, 5.0))),
        Ok(())
    );
    // At least 10^-4 units at 1,000, it may not, nor 2^-149 at the origin.
    assert_eq!(
        fit_tile(tile, Boxed::Within(1_000.0), Some((1e-4, 1e-4))),
        Err(too_big())
    );
    assert_eq!(
        fit_tile(
            rect(0.0, 0.0, 0.25, 1.0),
            Boxed::Within(1.0),
            Some((1.4e-45, 1.0))
        ),
        Err(too_big())
    );
    // Past `f32` around any box.
    assert_eq!(
        fit_tile(
            rect(0.0, 0.0, 3e38, 1.0),
            Boxed::Within(10.0),
            Some((1.0, 1.0))
        ),
        Err(too_big())
    );
    // A tile covering the box needs no least size.
    assert_eq!(
        fit_tile(rect(0.0, 0.0, 1.0, 1.0), Boxed::Within(1e30), None),
        Ok(())
    );
    // An exact box takes the tile usvg builds.
    assert_eq!(
        fit_tile(rect(0.0, 0.0, 1e-3, 1.0), bounds(1e6, 0.0, 1.0, 1.0), None),
        Err(too_big())
    );
    assert_eq!(fit_tile(tile, Boxed::Unbounded, None), Err(too_big()));
}

#[test]
fn a_raster_is_fitted_within_f32_however_its_aspect_falls() {
    let meet = AspectRatio::default();
    let slice = AspectRatio {
        slice: true,
        ..meet
    };
    // A viewport 100 by 10 near the origin holds any raster.
    assert_eq!(
        raster_fits((0.0, 0.0), ((100.0, 10.0), (100.0, 10.0)), meet, false),
        Ok(())
    );
    assert_eq!(
        raster_fits((0.0, 0.0), ((100.0, 10.0), (100.0, 10.0)), slice, false),
        Ok(())
    );
    // Sliced to cover 10^38, a raster's aspect passes `f32`.
    assert_eq!(
        raster_fits((0.0, 0.0), ((1e38, 1e38), (1e38, 1e38)), slice, false),
        Err(too_big())
    );
    // Met within 10^-43, its sides round to nothing.
    assert_eq!(
        raster_fits((0.0, 0.0), ((1e-43, 1e-43), (1e-43, 1e-43)), meet, false),
        Err(too_big())
    );
    // At 10^8, a side 10 / 16,384 wide is absorbed.
    assert_eq!(
        raster_fits((1e8, 0.0), ((100.0, 10.0), (100.0, 10.0)), meet, false),
        Err(too_big())
    );
    // Shaped as the raster, a viewport keeps its sides: 100 wide and at
    // least 100 / 16,384 tall at the origin, but not 10^8 down.
    let shaped = ((100.0, 1_638_400.0), (100.0, 100.0 / 16_384.0));
    assert_eq!(raster_fits((0.0, 0.0), shaped, meet, true), Ok(()));
    assert_eq!(raster_fits((0.0, 1e8), shaped, meet, true), Err(too_big()));
    // Stretched, usvg fits nothing.
    let none = AspectRatio {
        align: Align::None,
        ..meet
    };
    assert_eq!(
        raster_fits((1e8, 0.0), ((1e38, 1e38), (1e-43, 1e-43)), none, false),
        Ok(())
    );
}

#[test]
fn a_shape_s_bounds_are_charged_to_the_survey_s_tables() {
    let document = resvg::usvg::roxmltree::Document::parse(
        r#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="1" height="1"/></svg>"#,
    )
    .unwrap();
    let mut survey = Survey::new(
        super::super::Tree::of(&document),
        simplecss::StyleSheet::new(),
        10.0,
        super::super::Glyphs::new(std::sync::Arc::new(resvg::usvg::fontdb::Database::new())),
        u64::MAX,
    );
    let rect = document.root_element().first_element_child().unwrap();
    let before = survey.memo;
    assert!(
        survey
            .path_bounds(rect, &Inherited::default())
            .unwrap()
            .is_some()
    );
    assert!(survey.memo > before);
}
