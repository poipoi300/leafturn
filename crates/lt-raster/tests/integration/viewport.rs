//! Pixel-level reference checks for the reader viewport compositor.

use std::{num::NonZeroUsize, sync::Arc};

use lt_core::{
    geom::{Affine, Point, Rect, floor_clamped},
    pyramid::{Pyramid, TileGrid},
    view_transform::{FlipAxis, ViewTransform},
};
use lt_raster::{
    compose::{Composition, Filter, compose},
    image::Bgra8Image,
    source::LevelSprites,
    viewport::{Layer, Resolution, render},
};

const ONE: NonZeroUsize = NonZeroUsize::MIN;

fn layer(image: &Bgra8Image, gutter: u32, map: Affine) -> Layer {
    let pyramid = Pyramid::new(image.width(), image.height(), TileGrid::new(2, gutter));
    Layer {
        crop: pyramid.bounds(),
        source_to_device: map,
        source: Arc::new(LevelSprites::new(image.clone(), pyramid)),
    }
}

#[test]
fn rotated_and_flipped_pages_match_reference_sampling() {
    let source = Bgra8Image::from_fn(7, 5, |x, y| {
        [
            u8::try_from(x * 31).unwrap(),
            u8::try_from(y * 61).unwrap(),
            0,
            255,
        ]
    });
    let frame = Point::new(15.0, 12.0);
    let pivot = Point::new(14.5, 11.0);
    let display = Affine::scale(1.37, 1.37).then(Affine::translate(
        frame.x - 3.5 * 1.37,
        frame.y - 2.5 * 1.37,
    ));
    let mut transform = ViewTransform::default();
    transform.rotate(37.0, 0.0, frame, pivot);
    transform.flip(FlipAxis::Horizontal, true, frame, pivot);
    let source_to_device = display.then(transform.map(frame, 0.0));
    let extent = Rect::new(6.0, 5.0, 25.0, 20.0);
    let mut reference = Bgra8Image::filled(19, 15, [0; 4]);
    let inverse =
        Affine::translate(extent.min.x, extent.min.y).then(source_to_device.invert().unwrap());
    let threads = NonZeroUsize::new(3).unwrap();
    for filter in [Filter::Nearest, Filter::Bilinear] {
        for gutter in [0, 1] {
            let page = layer(&source, gutter, source_to_device);
            let output = render(
                std::slice::from_ref(&page),
                extent,
                filter,
                Resolution::Full,
                threads,
            );
            compose(
                &mut reference,
                &source,
                &Composition {
                    device_to_level: inverse,
                    filter,
                    background: [0; 4],
                },
                ONE,
            );
            assert_eq!(output, reference, "{filter:?}, gutter {gutter}");
            let preview = render(&[page], extent, filter, Resolution::Preview, ONE);
            assert_eq!((preview.width(), preview.height()), (7, 5));
        }
    }
    // NeeView rounds the displacement after each command. Undo the
    // rounded translation, viewport reflection and rotation separately.
    let output = render(
        &[layer(&source, 1, source_to_device)],
        extent,
        Filter::Nearest,
        Resolution::Full,
        ONE,
    );
    let (sin, cos) = 37.0_f64.to_radians().sin_cos();
    let (dx, dy) = (frame.x - pivot.x, frame.y - pivot.y);
    let rotated_x = frame.x + (pivot.x + dx * cos - dy * sin - frame.x).round_ties_even();
    let rotated_y = frame.y + (pivot.y + dx * sin + dy * cos - frame.y).round_ties_even();
    let flipped_x = frame.x + (2.0 * pivot.x - rotated_x - frame.x).round_ties_even();
    for y in 0..output.height() {
        for x in 0..output.width() {
            let reflected_x = flipped_x - (extent.min.x + f64::from(x) + 0.5);
            let dy = extent.min.y + f64::from(y) + 0.5 - rotated_y;
            let page_x = (reflected_x * cos + dy * sin) / 1.37 + 3.5;
            let page_y = (-reflected_x * sin + dy * cos) / 1.37 + 2.5;
            let expected = if (0.0..7.0).contains(&page_x) && (0.0..5.0).contains(&page_y) {
                source.pixel(floor_clamped(page_x, 6), floor_clamped(page_y, 4))
            } else {
                [0; 4]
            };
            assert_eq!(output.pixel(x, y), expected, "at {x},{y}");
        }
    }
}

#[test]
fn nearest_minification_keeps_level_zero_and_crops_each_layer() {
    let source = Bgra8Image::from_fn(36, 8, |x, _| {
        if x.is_multiple_of(2) {
            [255; 4]
        } else {
            [0, 0, 0, 255]
        }
    });
    let mut back = layer(&source, 1, Affine::scale(0.25, 0.25));
    back.crop.max.x = 18.0;
    let front = layer(
        &Bgra8Image::filled(1, 1, [0, 0, 0, 128]),
        1,
        Affine::translate(1.0, 0.0),
    );
    let layers = [back, front];
    let extent = Rect::from_size(9.0, 2.0);
    let nearest = render(&layers, extent, Filter::Nearest, Resolution::Full, ONE);
    let filtered = render(&layers, extent, Filter::Bilinear, Resolution::Full, ONE);
    assert_eq!(nearest.pixel(0, 0), [255; 4]);
    assert_eq!(nearest.pixel(1, 0), [187, 187, 187, 255]);
    assert_eq!(nearest.pixel(4, 0), [0; 4]);
    assert_eq!(filtered.pixel(0, 0), [188, 188, 188, 255]);
    assert_eq!(
        render(
            &layers,
            Rect::from_size(0.0, 2.0),
            Filter::Nearest,
            Resolution::Full,
            ONE
        )
        .as_bytes(),
        []
    );
    let singular = layer(&source, 1, Affine::scale(0.0, 1.0));
    assert_eq!(
        render(&[singular], extent, Filter::Bilinear, Resolution::Full, ONE).pixel(0, 0),
        [0; 4]
    );
}

#[test]
fn filtered_divided_pages_keep_hidden_texels_out_of_the_edge() {
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    const WHITE: [u8; 4] = [255; 4];
    let image = Bgra8Image::from_fn(8, 4, |x, _| if x < 3 { BLACK } else { WHITE });
    for (zoom, column) in [(2.0, 5), (0.5, 1), (0.25, 0)] {
        let mut page = layer(
            &image,
            1,
            Affine::scale(zoom, zoom).then(Affine::translate(0.25, 0.0)),
        );
        page.crop.max.x = 3.0;
        let extent = Rect::from_size(16.0, 4.0);
        let output = render(
            std::slice::from_ref(&page),
            extent,
            Filter::Bilinear,
            Resolution::Full,
            ONE,
        );
        assert_eq!(output.pixel(column, 0), BLACK, "zoom {zoom}");
        assert_eq!(output.pixel(column + 1, 0), [0; 4], "zoom {zoom}");
        page.crop = Rect::new(9.0, 0.0, 11.0, 2.0);
        let output = render(&[page], extent, Filter::Bilinear, Resolution::Full, ONE);
        assert!(output.as_bytes().iter().all(|&channel| channel == 0));
    }
}

#[test]
fn filtered_minification_keeps_the_last_coarse_texel_at_a_natural_edge() {
    let image = Bgra8Image::from_fn(5, 4, |x, _| if x == 4 { [255; 4] } else { [0, 0, 0, 255] });
    let extent = Rect::from_size(4.0, 2.0);
    let page = layer(
        &image,
        1,
        Affine::scale(0.5, 0.5).then(Affine::translate(0.25, 0.0)),
    );
    let output = render(&[page], extent, Filter::Bilinear, Resolution::Full, ONE);
    assert_eq!(output.pixel(2, 0), [225, 225, 225, 255]);
    assert_eq!(output.pixel(3, 0), [0; 4]);
}

#[test]
fn filtered_subpixel_crop_reconstructs_its_overlapping_texel() {
    let color = [175, 52, 109, 255];
    let source = Bgra8Image::from_fn(2, 1, |x, _| if x == 0 { color } else { [255; 4] });
    let mut page = layer(&source, 1, Affine::scale(4.0, 4.0));
    page.crop = Rect::new(0.05, 0.0, 0.25, 1.0);
    let extent = Rect::from_size(3.0, 1.0);
    let output = render(&[page], extent, Filter::Bilinear, Resolution::Full, ONE);
    assert_eq!(output.pixel(0, 0), color);
    assert_eq!(output.pixel(1, 0), [0; 4]);
}
