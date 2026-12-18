//! The colour conversion's peak memory (issue #381). A counting allocator
//! measures what each colour-managed conversion holds at once. A converted
//! frame may hold its input, its outputs and a small bounded workspace, never
//! a whole-frame linear-light plane.
//!
//! The allocator counts every thread, so this binary holds one test.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use lt_core::pyramid::{Pyramid, TileGrid};
use lt_format_api::{AlphaMode, ColorInfo, ColorModel, PixelFormat};
use lt_raster::color::{CONVERSION_CHUNK_BYTES, ColorMetadata, ColorPipeline};
use lt_raster::thumbnail::{ThumbnailPolicy, render_color_managed};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards to the system allocator unchanged and only counts sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            grow(layout.size());
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `GlobalAlloc::dealloc`'s contract.
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::SeqCst);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller upholds `GlobalAlloc::realloc`'s contract.
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            if size >= layout.size() {
                grow(size - layout.size());
            } else {
                LIVE.fetch_sub(layout.size() - size, Ordering::SeqCst);
            }
        }
        moved
    }
}

fn grow(bytes: usize) {
    let live = LIVE.fetch_add(bytes, Ordering::SeqCst) + bytes;
    PEAK.fetch_max(live, Ordering::SeqCst);
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MIB: u64 = 1 << 20;

/// The most bytes `run` holds at once beyond what was live before it,
/// counting its input as live, and what it returned.
fn peak_of<T>(input: Vec<u8>, run: impl FnOnce(Vec<u8>) -> T) -> (u64, T) {
    let input_bytes = input.capacity();
    let before = LIVE.load(Ordering::SeqCst) - input_bytes;
    PEAK.store(LIVE.load(Ordering::SeqCst), Ordering::SeqCst);
    let output = run(input);
    let peak = PEAK.load(Ordering::SeqCst) - before;
    (peak as u64, output)
}

fn pipeline(model: ColorModel, icc: Option<&[u8]>) -> ColorPipeline {
    ColorPipeline::sdr_srgb(ColorMetadata {
        info: ColorInfo {
            model,
            bit_depth: 8,
            cicp: None,
            icc_oversized: false,
            icc_cap_bytes: None,
        },
        alpha: AlphaMode::Straight,
        icc_profile: icc,
    })
}

fn frame(width: u32, height: u32, format: PixelFormat) -> Vec<u8> {
    let bytes = width * height * format.bytes_per_pixel();
    (0..bytes)
        .map(|index| u8::try_from((index * 37 + index / 7) % 251).unwrap())
        .collect()
}

fn pyramid_bytes(width: u32, height: u32) -> u64 {
    let pyramid = Pyramid::new(width, height, TileGrid::DEFAULT);
    (0..=pyramid.top_level())
        .map(|level| {
            let size = pyramid.level(level);
            u64::from(size.width) * u64::from(size.height) * 4
        })
        .sum()
}

#[test]
fn a_tagged_frame_converts_within_its_input_outputs_and_a_bounded_workspace() {
    let p3 = moxcms::ColorProfile::new_display_p3().encode().unwrap();
    let tagged = pipeline(ColorModel::Rgb, Some(&p3));
    let gray = pipeline(ColorModel::Gray, None);
    let gray_icc = moxcms::ColorProfile::new_gray_with_gamma(1.8)
        .encode()
        .unwrap();
    let gray_tagged = pipeline(ColorModel::Gray, Some(&gray_icc));
    let cmyk = pipeline(ColorModel::Cmyk, None);
    let cases = [
        (&tagged, PixelFormat::Rgba8),
        (&tagged, PixelFormat::Rgba16),
        (&gray, PixelFormat::Gray8),
        (&gray_tagged, PixelFormat::Gray8),
        (&cmyk, PixelFormat::Cmyk8),
    ];
    // A wide, thin frame: its line buffers grow with its width, not its size.
    for (width, height) in [(640, 480), (20_000, 6)] {
        for (pipeline, format) in cases {
            converts_within_bounds(pipeline, format, width, height);
        }
    }
}

fn converts_within_bounds(pipeline: &ColorPipeline, format: PixelFormat, width: u32, height: u32) {
    let case = format!("{format:?} {width}x{height}");
    assert!(!pipeline.is_srgb_passthrough(format), "{case}");
    let frame_bytes = u64::from(width * height * format.bytes_per_pixel());
    let plane = u64::from(width * height) * 4;
    for orientation in [1, 3, 6] {
        let rotated = orientation >= 5;
        let (out_w, out_h) = if rotated {
            (height, width)
        } else {
            (width, height)
        };

        // Two lines of linear light a level at 16 bytes a pixel, each level
        // half as wide as the one below: under 64 bytes a column in all.
        let lines = 64 * u64::from(out_w);
        let (peak, sprites) = peak_of(frame(width, height, format), |pixels| {
            pipeline
                .build_level_sprites(width, height, format, pixels, orientation)
                .unwrap()
        });
        drop(sprites);
        // An orientation that swaps the axes first copies the frame.
        let turned = if rotated { frame_bytes } else { 0 };
        let bound = frame_bytes + turned.max(pyramid_bytes(out_w, out_h) + MIB + lines);
        let model =
            frame_bytes + pipeline.level_sprites_workspace(width, height, format, orientation);
        assert!(
            peak <= bound.min(model),
            "level sprites {case} orientation {orientation}: {peak} > {bound} or {model}"
        );

        let (peak, image) = peak_of(frame(width, height, format), |pixels| {
            pipeline
                .convert_to_oriented_bgra(width, height, format, pixels, orientation)
                .unwrap()
        });
        assert_eq!((image.width(), image.height()), (out_w, out_h));
        drop(image);
        let bound = frame_bytes + turned.max(plane + MIB);
        let model =
            frame_bytes + pipeline.oriented_bgra_workspace(width, height, format, orientation);
        assert!(
            peak <= bound.min(model),
            "oriented BGRA {case} orientation {orientation}: {peak} > {bound} or {model}"
        );
    }

    let (peak, rgba) = peak_of(frame(width, height, format), |pixels| {
        pipeline
            .convert_to_rgba8(width, height, format, pixels)
            .unwrap()
    });
    assert_eq!(rgba.len() as u64, plane);
    drop(rgba);
    let bound = frame_bytes + plane + MIB;
    let model = frame_bytes + pipeline.rgba8_workspace(width, height, format);
    assert!(
        peak <= bound.min(model),
        "RGBA8 {case}: {peak} > {bound} or {model}"
    );

    let policy = ThumbnailPolicy::default();
    let scaler = policy.max_scratch_bytes() + policy.max_output_bytes();
    for orientation in [1, 6] {
        let (peak, thumbnail) = peak_of(frame(width, height, format), |pixels| {
            render_color_managed(width, height, format, pixels, orientation, pipeline, policy)
                .unwrap()
        });
        drop(thumbnail);
        let bound = frame_bytes + scaler + CONVERSION_CHUNK_BYTES;
        assert!(
            peak <= bound,
            "thumbnail {case} orientation {orientation}: {peak} > {bound}"
        );
    }
}
