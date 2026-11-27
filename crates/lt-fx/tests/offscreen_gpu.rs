//! The offscreen pass against the CPU reference compositor on a real adapter.
//!
//! Hosted macOS and Windows runners have no guaranteed GPU adapter, so these
//! run on Linux, where CI installs Mesa's software Vulkan driver. Set
//! `LT_FX_DEVICE_ID` (hex PCI id) to pick an adapter.
#![cfg(target_os = "linux")]

use std::num::NonZeroUsize;

use lt_core::geom::Affine;
use lt_fx::offscreen::{FxError, Offscreen};
use lt_raster::compose::{Composition, Filter, compose};
use lt_raster::image::Bgra8Image;
use lt_raster::source::Pattern;

fn offscreen() -> Offscreen {
    let device = std::env::var("LT_FX_DEVICE_ID")
        .ok()
        .filter(|id| !id.is_empty())
        .map(|id| u32::from_str_radix(id.trim_start_matches("0x"), 16).expect("hex device id"));
    Offscreen::new(device).expect("a GPU adapter")
}

fn source() -> Bgra8Image {
    Bgra8Image::from_fn(700, 500, |x, y| {
        Pattern::Scene.sample(x * 4, y * 4, 2800, 2000)
    })
}

fn rotated(filter: Filter) -> Composition {
    Composition {
        device_to_level: Affine::translate(-166.5, -100.0)
            .then(Affine::rotate(0.37))
            .then(Affine::scale(1.3, 1.3))
            .then(Affine::translate(350.0, 250.0)),
        filter,
        background: [30, 60, 90, 255],
    }
}

/// Share of pixels whose largest channel difference exceeds `tolerance`.
fn mismatch_share(a: &Bgra8Image, b: &Bgra8Image, tolerance: u8) -> f64 {
    let over = a
        .as_bytes()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_bytes().as_chunks::<4>().0)
        .filter(|(p, q)| {
            p.iter()
                .zip(q.iter())
                .any(|(x, y)| x.abs_diff(*y) > tolerance)
        })
        .count();
    #[allow(clippy::cast_precision_loss)] // A share for a threshold.
    let share = over as f64 / (a.as_bytes().len() / 4) as f64;
    share
}

#[test]
fn the_offscreen_pass_matches_the_cpu_reference() {
    let mut gpu = offscreen();
    let level = source();
    let uploaded = gpu.upload(&level).expect("source fits");
    // 333 px rows need padding to the 256-byte copy alignment.
    for filter in [Filter::Bilinear, Filter::Nearest] {
        let job = rotated(filter);
        let mut reference = Bgra8Image::filled(333, 211, [0; 4]);
        compose(
            &mut reference,
            &level,
            &job,
            NonZeroUsize::new(4).expect("non-zero"),
        );
        let mut out = Bgra8Image::filled(333, 211, [0; 4]);
        let timing = gpu.render(&uploaded, &job, &mut out).expect("pass runs");
        assert!(timing.readback > std::time::Duration::ZERO);
        assert_eq!(timing.gpu.is_some(), gpu.has_timestamps());
        // Outline pixels can flip between source and background where f32
        // and f64 disagree on a boundary; texels may differ by filter precision.
        let share = mismatch_share(&out, &reference, 3);
        assert!(
            share < 0.005,
            "{filter:?}: {share:.4} of pixels differ by more than 3 codes"
        );
    }
    assert!(!gpu.info().name.is_empty());
}

#[test]
fn translucent_sources_composite_over_a_translucent_background_like_the_reference() {
    let mut gpu = offscreen();
    // Alpha ramps from 64 to 255 across the source, so filtering mixes
    // texels of different coverage.
    let level = Bgra8Image::from_fn(300, 200, |x, y| {
        let [b, g, r, _] = Pattern::Scene.sample(x * 8, y * 8, 2400, 1600);
        [
            b,
            g,
            r,
            u8::try_from(64 + x * 191 / 299).expect("ramp stays in u8"),
        ]
    });
    let uploaded = gpu.upload(&level).expect("source fits");
    for filter in [Filter::Bilinear, Filter::Nearest] {
        let job = Composition {
            background: [200, 40, 90, 160],
            ..rotated(filter)
        };
        let mut reference = Bgra8Image::filled(257, 181, [0; 4]);
        compose(
            &mut reference,
            &level,
            &job,
            NonZeroUsize::new(4).expect("non-zero"),
        );
        let mut out = Bgra8Image::filled(257, 181, [0; 4]);
        gpu.render(&uploaded, &job, &mut out).expect("pass runs");
        let share = mismatch_share(&out, &reference, 3);
        assert!(
            share < 0.005,
            "{filter:?}: {share:.4} of pixels differ by more than 3 codes"
        );
    }
}

#[test]
fn passes_pipeline_through_the_readback_ring_in_order() {
    let mut gpu = offscreen();
    let level = source();
    let uploaded = gpu.upload(&level).expect("source fits");
    let job = rotated(Filter::Bilinear);
    let first = gpu.submit(&uploaded, &job, 256, 128).expect("slot free");
    let second = gpu.submit(&uploaded, &job, 256, 128).expect("slot free");
    let third = gpu.submit(&uploaded, &job, 256, 128).expect("slot free");
    assert!(
        matches!(
            gpu.submit(&uploaded, &job, 256, 128),
            Err(FxError::RingFull)
        ),
        "the ring is full"
    );
    let mut out = Bgra8Image::filled(256, 128, [0; 4]);
    assert!(
        matches!(
            gpu.render(&uploaded, &job, &mut out),
            Err(FxError::TargetBusy)
        ),
        "a call that waits for its own pass needs the ring idle"
    );
    assert!(
        matches!(gpu.finish(&second, &mut out), Err(FxError::OutOfOrder)),
        "finish runs in order"
    );
    gpu.finish(&first, &mut out).expect("oldest finishes");
    assert!(
        matches!(gpu.finish(&first, &mut out), Err(FxError::OutOfOrder)),
        "a ticket finishes once"
    );
    let reference = out.clone();
    let fourth = gpu.submit(&uploaded, &job, 256, 128).expect("a slot freed");
    for ticket in [second, third, fourth] {
        let mut later = Bgra8Image::filled(256, 128, [0; 4]);
        gpu.finish(&ticket, &mut later).expect("in order");
        assert_eq!(later, reference);
    }
}

#[test]
fn sizes_beyond_the_device_fail_loudly() {
    let gpu = offscreen();
    let empty = Bgra8Image::filled(0, 4, [0; 4]);
    let error = gpu.upload(&empty).expect_err("empty textures are rejected");
    assert!(matches!(error, FxError::TooLarge { width: 0, .. }));
    assert!(error.to_string().contains("texture limit"));
    assert!(
        Offscreen::new(Some(0xdead_beef))
            .is_err_and(|e| e.to_string() == "no GPU adapter: PCI device 0xdeadbeef not found")
    );
}
