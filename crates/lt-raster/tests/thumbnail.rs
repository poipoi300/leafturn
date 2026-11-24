//! Scale and encoding policy for private thumbnails.

use lt_raster::{
    image::Bgra8Image,
    thumbnail::{
        DEFAULT_LONG_EDGE, DEFAULT_QUALITY, Thumbnail, ThumbnailPolicy, render, render_rgba,
    },
};

/// Walks a JPEG's marker segments up to the start of scan and returns each
/// marker code.
fn markers(jpeg: &[u8]) -> Vec<u8> {
    assert_eq!(&jpeg[..2], [0xFF, 0xD8], "starts with SOI");
    let mut found = Vec::new();
    let mut at = 2;
    loop {
        assert_eq!(jpeg[at], 0xFF, "marker at {at}");
        let marker = jpeg[at + 1];
        found.push(marker);
        if marker == 0xDA {
            return found;
        }
        at += 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
    }
}

fn gradient(width: u32, height: u32) -> Bgra8Image {
    Bgra8Image::from_fn(width, height, |x, y| {
        let level = |v: u32, n: u32| u8::try_from(v * 255 / (n - 1).max(1)).unwrap();
        [level(x, width), level(y, height), 90, 255]
    })
}

#[test]
fn thumbnail_default_keeps_aspect_at_the_configured_size() {
    // The defaults are NeeView's: 256 px, JPEG quality 80.
    let policy = ThumbnailPolicy::default();
    assert_eq!((DEFAULT_LONG_EDGE, DEFAULT_QUALITY), (256, 80));
    assert_eq!((policy.long_edge(), policy.quality()), (256, 80));

    // The long edge is the configured size and the ratio survives, for wide,
    // tall and square pages, and large pages are never padded or cropped.
    for (source, expected) in [
        ((1024, 512), (256, 128)),
        ((512, 1024), (128, 256)),
        ((600, 600), (256, 256)),
        ((6000, 4000), (256, 171)),
        ((4000, 6000), (171, 256)),
    ] {
        let page = gradient(source.0, source.1);
        let thumbnail = render(&page, policy).unwrap();
        assert_eq!(
            (thumbnail.image.width(), thumbnail.image.height()),
            expected,
            "{source:?}"
        );
        let ratio = |w: u32, h: u32| f64::from(w) / f64::from(h);
        let drift = ratio(source.0, source.1) - ratio(expected.0, expected.1);
        assert!(drift.abs() < 0.01, "{source:?} drifted {drift}");
    }

    // A page smaller than the thumbnail stays at its own size: no upscaling.
    let small = render(&gradient(40, 30), policy).unwrap();
    assert_eq!((small.image.width(), small.image.height()), (40, 30));

    // A configured size takes effect, within NeeView's bounds.
    let wide = render(&gradient(1000, 500), ThumbnailPolicy::new(128, 80)).unwrap();
    assert_eq!((wide.image.width(), wide.image.height()), (128, 64));
    assert_eq!(ThumbnailPolicy::new(1, 1).long_edge(), 64);

    // The scale is an average, not a nearest-neighbour pick: the middle of a
    // two-tone page lands between its tones.
    let stripes = Bgra8Image::from_fn(512, 4, |x, _| {
        if x % 2 == 0 {
            [0, 0, 0, 255]
        } else {
            [255, 255, 255, 255]
        }
    });
    let averaged = render(&stripes, policy).unwrap().image.pixel(100, 0);
    assert!(
        averaged[0].abs_diff(188) <= 2,
        "half black, half white in linear light is sRGB 188, got {averaged:?}"
    );

    // The encoding is a baseline JPEG that decodes back to the same size, and
    // carries no metadata beyond the JFIF header: no EXIF, ICC or comment can
    // say where the source lives.
    let thumbnail = render(&gradient(1024, 512), policy).unwrap();
    let found = markers(&thumbnail.jpeg);
    assert!(found.contains(&0xC0), "baseline DCT frame: {found:x?}");
    assert!(
        found.iter().all(|m| !matches!(m, 0xE1..=0xEF | 0xFE)),
        "only JFIF metadata may appear: {found:x?}"
    );
    let stored = Thumbnail::from_jpeg(thumbnail.jpeg.clone()).unwrap();
    assert_eq!((stored.image.width(), stored.image.height()), (256, 128));
    let (kept, back) = (thumbnail.image.pixel(128, 64), stored.image.pixel(128, 64));
    for channel in 0..3 {
        assert!(
            kept[channel].abs_diff(back[channel]) <= 6,
            "{kept:?} vs {back:?}"
        );
    }

    // Quality changes the bytes, and the generation tells the two apart so a
    // cache never serves one for the other.
    let low = ThumbnailPolicy::new(256, 20);
    let rough = render(&gradient(1024, 512), low).unwrap();
    assert!(rough.jpeg.len() < thumbnail.jpeg.len());
    assert_ne!(low.generation(), policy.generation());
    assert_ne!(
        ThumbnailPolicy::new(128, 80).generation(),
        policy.generation()
    );

    // Alpha is flattened onto NeeView's white matte, so a transparent page
    // never turns black and a half-covered pixel mixes with white.
    let clear = Bgra8Image::filled(64, 64, [0, 0, 0, 0]);
    assert_eq!(
        render(&clear, policy).unwrap().image.pixel(3, 3),
        [255, 255, 255, 255]
    );
    let half = Bgra8Image::filled(64, 64, [0, 0, 0, 128]);
    let mixed = render(&half, policy).unwrap().image.pixel(3, 3);
    assert!(
        mixed[0] > 150 && mixed[0] < 200 && mixed[3] == 255,
        "{mixed:?}"
    );

    // Orientation is applied before scaling: EXIF 6 turns a wide page tall.
    let rgba = vec![200u8; 600 * 300 * 4];
    let turned = render_rgba(600, 300, rgba, 6, policy).unwrap();
    assert_eq!((turned.image.width(), turned.image.height()), (128, 256));

    // The memory charge covers the largest thumbnail the policy can make.
    assert!(policy.max_output_bytes() >= u64::try_from(thumbnail.image.as_bytes().len()).unwrap());
    assert_eq!(policy.max_output_bytes(), 256 * 256 * 4);
    assert!(policy.max_scratch_bytes() > policy.max_output_bytes());
    assert_eq!(thumbnail.resident_bytes(), 256 * 128 * 4);

    // The charge covers a square, high-entropy, top-quality thumbnail too.
    let noise = Bgra8Image::from_fn(600, 600, |x, y| {
        let h = x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503);
        h.to_le_bytes()[..3]
            .try_into()
            .map_or([0; 4], |[a, b, c]: [u8; 3]| [a, b, c, 255])
    });
    let top = ThumbnailPolicy::new(256, 100);
    let square = render(&noise, top).unwrap();
    assert!(square.resident_bytes() <= top.max_output_bytes());
    assert_eq!(square.resident_bytes(), top.max_output_bytes());

    // A page with no pixels has no thumbnail, and says so.
    let empty = Bgra8Image::from_raw(0, 5, Vec::new());
    assert!(
        render(&empty, policy)
            .unwrap_err()
            .to_string()
            .contains("no pixels")
    );
}
