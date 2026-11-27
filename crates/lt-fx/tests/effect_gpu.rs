//! The WGSL effects against the CPU oracle in `lt_raster::effect`, on a
//! real adapter, and their cost at 1440p.
//!
//! Hosted macOS and Windows runners have no guaranteed GPU adapter, so these
//! run on Linux, where CI installs Mesa's software Vulkan driver. Set
//! `LT_FX_DEVICE_ID` (hex PCI id) to pick an adapter; run with
//! `--nocapture` to see the measured differences and timings, and see
//! RFC 0178 for how the 1440p budget is measured.
#![cfg(target_os = "linux")]

use std::num::NonZeroUsize;
use std::time::Duration;

use lt_core::effect::{
    Bloom, Blur, ColorSelect, Effect, EffectChain, EffectType, Level, Magnify, ParamKind,
    ParamValue, Pixelate, Ripple, Swirl,
};
use lt_core::geom::Point;
use lt_fx::FxError;
use lt_fx::effect::EffectRenderer;
use lt_raster::effect::{self as oracle, RenderScale};
use lt_raster::image::Bgra8Image;
use lt_raster::source::Pattern;

fn renderer() -> EffectRenderer {
    let device = std::env::var("LT_FX_DEVICE_ID")
        .ok()
        .filter(|id| !id.is_empty())
        .map(|id| u32::from_str_radix(id.trim_start_matches("0x"), 16).expect("hex device id"));
    EffectRenderer::new(device).expect("a GPU adapter")
}

fn threads() -> NonZeroUsize {
    NonZeroUsize::new(4).expect("non-zero")
}

/// Hashed colours, every pixel unlike its neighbours, with alphas cycling
/// through opaque, partial and transparent: the worst case for sampling.
fn sharp(width: u32, height: u32) -> Bgra8Image {
    const ALPHAS: [u8; 7] = [255, 255, 192, 0, 255, 64, 255];
    let byte = |value: u32| u8::try_from(value % 256).expect("reduced below 256");
    Bgra8Image::from_fn(width, height, |x, y| {
        [
            byte(x * 37 + y * 91 + 13),
            byte(x * 53 + y * 17 + 101),
            byte(x * 29 + y * 71 + 197),
            ALPHAS[usize::try_from((x + 2 * y) % 7).expect("index below 7")],
        ]
    })
}

/// A photograph-like scene with an alpha ramp across it.
fn smooth(width: u32, height: u32) -> Bgra8Image {
    Bgra8Image::from_fn(width, height, |x, y| {
        let [b, g, r, _] = Pattern::Scene.sample(x * 8, y * 8, width * 8, height * 8);
        let ramp = 40 + x * 215 / width.max(2).saturating_sub(1).max(1);
        [b, g, r, u8::try_from(ramp.min(255)).expect("clamped")]
    })
}

/// The largest difference between two images in 8-bit codes, comparing
/// premultiplied colour and alpha, so the colour of nearly transparent
/// pixels, which nothing shows, does not count at full weight.
fn difference(a: &Bgra8Image, b: &Bgra8Image) -> f32 {
    assert_eq!((a.width(), a.height()), (b.width(), b.height()));
    a.as_bytes()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_bytes().as_chunks::<4>().0)
        .map(|(p, q)| {
            let premultiplied = |pixel: &[u8; 4], channel: usize| {
                f32::from(pixel[channel]) * f32::from(pixel[3]) / 255.0
            };
            (0..3)
                .map(|channel| (premultiplied(p, channel) - premultiplied(q, channel)).abs())
                .fold(f32::from(p[3].abs_diff(q[3])), f32::max)
        })
        .fold(0.0, f32::max)
}

/// RFC 0178's tolerance for each effect, in codes of premultiplied colour
/// and alpha. Colour effects differ only by GPU division and fused
/// multiply-adds; spatial ones also move their samples by the error WGSL
/// allows `sqrt`, `sin` and `cos`, which edges between unlike pixels turn
/// into a code.
fn tolerance(kind: EffectType) -> f32 {
    match kind {
        EffectType::Level
        | EffectType::Hsv
        | EffectType::ColorSelect
        | EffectType::Colorize
        | EffectType::Bloom
        | EffectType::Monochrome
        | EffectType::ColorTone
        | EffectType::Blur
        | EffectType::Sharpen
        | EffectType::Embossed
        | EffectType::Pixelate => 1.0,
        EffectType::Magnify | EffectType::Ripple | EffectType::Swirl => 2.0,
    }
}

/// Every effect with its defaults, all its numbers at their minimums, all at
/// their maximums, and a middle setting chosen to exercise its maths.
fn cases() -> Vec<Effect> {
    let mut effects = Vec::new();
    for kind in EffectType::ALL {
        let base = kind.default_effect();
        effects.push(base.clone());
        for pick_max in [false, true] {
            let mut effect = base.clone();
            for spec in kind.params() {
                if let ParamKind::Number { min, max, .. } = spec.kind {
                    let value = if pick_max { max } else { min };
                    effect
                        .set(spec.key, ParamValue::Number(value))
                        .expect("bounds are valid values");
                }
            }
            effects.push(effect);
        }
    }
    let off_centre = Point::new(0.3, 0.6);
    effects.extend([
        Effect::Level(Level {
            black: 0.1,
            white: 0.9,
            center: 0.4,
            minimum: 0.05,
            maximum: 0.95,
        }),
        Effect::ColorSelect(ColorSelect {
            hue: 200.0,
            range: 0.3,
            curve: 0.05,
        }),
        Effect::Blur(Blur { radius: 3.0 }),
        // Alpha below and above 1 before the clamp, and premultiplied colour
        // brighter than its alpha.
        Effect::Bloom(Bloom {
            base_intensity: 0.8,
            base_saturation: 1.5,
            bloom_intensity: 1.25,
            bloom_saturation: 0.5,
            threshold: 0.3,
        }),
        Effect::Pixelate(Pixelate { pixelation: 0.4 }),
        Effect::Magnify(Magnify {
            center: off_centre,
            amount: 0.8,
            inner_radius: 0.1,
            outer_radius: 0.5,
        }),
        Effect::Ripple(Ripple {
            center: off_centre,
            frequency: 70.0,
            magnitude: 0.3,
            phase: 55.0,
        }),
        Effect::Swirl(Swirl {
            center: off_centre,
            twist_amount: -35.0,
        }),
    ]);
    effects
}

fn cpu(chain: &EffectChain, image: &Bgra8Image, scale: RenderScale) -> Bgra8Image {
    oracle::apply_chain(chain, image, scale, threads())
}

#[test]
fn every_effect_matches_the_cpu_oracle_within_its_tolerance() {
    let mut gpu = renderer();
    let images = [
        ("sharp 61x37", sharp(61, 37)),
        ("smooth 257x181", smooth(257, 181)),
        ("1x1", sharp(1, 1)),
        ("1x9", sharp(1, 9)),
        ("9x1", sharp(9, 1)),
    ];
    let mut worst = std::collections::BTreeMap::new();
    for effect in cases() {
        let chain = EffectChain::new([effect.clone()]);
        for (name, image) in &images {
            let expected = cpu(&chain, image, RenderScale::UNIT);
            let (out, _) = gpu
                .apply_chain(&chain, image, RenderScale::UNIT)
                .expect("the pass runs");
            let diff = difference(&out, &expected);
            let kind = effect.kind();
            assert!(
                diff <= tolerance(kind),
                "{effect:?} on {name}: {diff} codes over {}",
                tolerance(kind)
            );
            let entry = worst.entry(kind.name()).or_insert(0.0f32);
            *entry = entry.max(diff);
        }
    }
    for (kind, diff) in &worst {
        println!("{kind}: largest difference {diff:.2} codes");
    }
    println!("adapter: {:?}", gpu.info());
}

/// The parity difference weighs colour by alpha, so it cannot see colour
/// under no coverage. These passes keep the source's alpha, so every pixel
/// the source leaves transparent must come out transparent black on both
/// renderers.
#[test]
fn passes_that_keep_alpha_leave_transparent_pixels_transparent_black() {
    let mut gpu = renderer();
    let image = sharp(61, 37);
    let hidden = image
        .as_bytes()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[3] == 0)
        .count();
    assert!(hidden > 0, "the image has transparent pixels");
    for kind in [EffectType::Embossed, EffectType::Sharpen] {
        let chain = EffectChain::new([kind.default_effect()]);
        let (on_gpu, _) = gpu
            .apply_chain(&chain, &image, RenderScale::UNIT)
            .expect("the pass runs");
        let on_cpu = cpu(&chain, &image, RenderScale::UNIT);
        for (name, out) in [("GPU", &on_gpu), ("CPU", &on_cpu)] {
            let shown = out
                .as_bytes()
                .as_chunks::<4>()
                .0
                .iter()
                .zip(image.as_bytes().as_chunks::<4>().0)
                .filter(|(shown, source)| source[3] == 0 && **shown != [0; 4])
                .count();
            assert_eq!(shown, 0, "{kind:?} on the {name} shows hidden colour");
        }
    }
}

#[test]
fn a_scale_without_a_density_runs_as_one_on_the_gpu() {
    let mut gpu = renderer();
    let image = smooth(48, 32);
    let chain = EffectChain::new([
        EffectType::Pixelate.default_effect(),
        Effect::Blur(Blur { radius: 3.0 }),
    ]);
    let (unit, _) = gpu
        .apply_chain(&chain, &image, RenderScale::UNIT)
        .expect("the chain runs");
    for resolution in [0.0, f32::NAN] {
        let scale = RenderScale {
            device: 1.0,
            resolution,
        };
        let (out, _) = gpu.apply_chain(&chain, &image, scale).expect("it runs");
        assert_eq!(out, unit, "resolution {resolution}");
    }
}

#[test]
fn chains_match_the_cpu_oracle_pass_by_pass() {
    let mut gpu = renderer();
    let image = smooth(129, 77);
    let scale = RenderScale {
        device: 1.5,
        resolution: 1.0 / 3.0,
    };
    // Bottom layer first: a blur of 9 px at this scale (radius 2), a hue
    // turn, then a swirl.
    let chain = EffectChain::new([
        Effect::Blur(Blur { radius: 9.0 }),
        EffectType::Hsv.default_effect(),
        Effect::Swirl(Swirl::default()),
    ]);
    let expected = cpu(&chain, &image, scale);
    let (out, timing) = gpu
        .apply_chain(&chain, &image, scale)
        .expect("the chain runs");
    assert!(difference(&out, &expected) <= 2.0);
    assert_eq!(timing.gpu.is_some(), gpu.has_timestamps());
}

#[test]
fn empty_chains_and_still_blurs_copy_the_source() {
    let mut gpu = renderer();
    let image = sharp(33, 9);
    for chain in [
        EffectChain::new([]),
        EffectChain::new([Effect::Blur(Blur { radius: 0.0 })]),
    ] {
        let (out, timing) = gpu
            .apply_chain(&chain, &image, RenderScale::UNIT)
            .expect("the copy runs");
        assert_eq!(out, image);
        assert_eq!(timing.gpu, None, "no pass ran to time");
    }
}

#[test]
fn chains_longer_than_a_stack_still_run() {
    let mut gpu = renderer();
    let image = smooth(40, 30);
    // Twelve blurs need 24 stages, more than ten layers ever do.
    let chain = EffectChain::new((0..12).map(|_| Effect::Blur(Blur { radius: 1.0 })));
    let expected = cpu(&chain, &image, RenderScale::UNIT);
    let (out, _) = gpu
        .apply_chain(&chain, &image, RenderScale::UNIT)
        .expect("the chain runs");
    // Twelve rounded passes may each move a code.
    assert!(difference(&out, &expected) <= 3.0);
}

#[test]
fn passes_pipeline_through_the_readback_ring_in_order() {
    let mut gpu = renderer();
    let image = smooth(64, 32);
    let chain = EffectChain::new([EffectType::Ripple.default_effect()]);
    assert!(
        matches!(
            gpu.submit(&chain, RenderScale::UNIT),
            Err(FxError::NoSource)
        ),
        "nothing was uploaded"
    );
    gpu.upload(&image).expect("fits");
    let first = gpu.submit(&chain, RenderScale::UNIT).expect("slot free");
    let second = gpu.submit(&chain, RenderScale::UNIT).expect("slot free");
    let third = gpu.submit(&chain, RenderScale::UNIT).expect("slot free");
    assert!(matches!(
        gpu.submit(&chain, RenderScale::UNIT),
        Err(FxError::RingFull)
    ));
    assert!(
        matches!(gpu.upload(&smooth(8, 8)), Err(FxError::TargetBusy)),
        "the size cannot change under pending passes"
    );
    assert!(
        matches!(
            gpu.apply_chain(&chain, &image, RenderScale::UNIT),
            Err(FxError::TargetBusy)
        ),
        "a call that waits for its own chain needs the ring idle"
    );
    let mut out = Bgra8Image::filled(64, 32, [0; 4]);
    assert!(matches!(
        gpu.finish(&second, &mut out),
        Err(FxError::OutOfOrder)
    ));
    gpu.finish(&first, &mut out).expect("oldest finishes");
    let reference = out.clone();
    for ticket in [second, third] {
        let mut later = Bgra8Image::filled(64, 32, [0; 4]);
        gpu.finish(&ticket, &mut later).expect("in order");
        assert_eq!(later, reference);
    }
    assert!(matches!(
        gpu.upload(&Bgra8Image::filled(0, 3, [0; 4])),
        Err(FxError::TooLarge { width: 0, .. })
    ));
}

#[derive(Debug, Default)]
struct Summary {
    p50: f64,
    p95: f64,
    max: f64,
}

fn summary(mut samples: Vec<Duration>) -> Summary {
    if samples.is_empty() {
        return Summary::default();
    }
    samples.sort_unstable();
    let at = |share: f64| {
        // An index into a short sample list.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let index = ((samples.len() - 1) as f64 * share).round() as usize;
        samples[index].as_secs_f64() * 1000.0
    };
    Summary {
        p50: at(0.5),
        p95: at(0.95),
        max: at(1.0),
    }
}

/// RFC 0178's budget: one effect pass with its readback at 1440p, from
/// submission until the pixels are in CPU memory, p95. It binds discrete
/// GPUs; integrated ones share memory bandwidth with the CPU, and their
/// timings are reported for the RFC without failing the run.
const BUDGET_MS: f64 = 4.0;

/// What ran over [`BUDGET_MS`] at p95.
struct Over {
    /// By the time until the pixels are in CPU memory.
    latency: Vec<String>,
    /// By the GPU's own time for the pass.
    gpu: Vec<String>,
}

/// Times every effect at its defaults, and Blur at radius 100, over 5
/// warm-up and 120 measured passes at 1440p, printing each.
fn measure(gpu: &mut EffectRenderer) -> Over {
    let hardware = gpu.info().is_hardware();
    // A CPU rasterizer measures nothing useful at 1440p; it runs the same
    // passes small so the harness still exercises them.
    let (width, height, frames) = if hardware {
        (2560, 1440, 120)
    } else {
        (160, 90, 2)
    };
    let image = smooth(width, height);
    gpu.upload(&image).expect("fits");
    let mut out = Bgra8Image::filled(width, height, [0; 4]);
    let mut configurations: Vec<(String, Effect)> = EffectType::ALL
        .into_iter()
        .map(|kind| (format!("{} (defaults)", kind.name()), kind.default_effect()))
        .collect();
    configurations.push((
        "Blur (radius 100)".to_owned(),
        Effect::Blur(Blur { radius: 100.0 }),
    ));
    println!(
        "adapter: {:?}, {width}x{height}, {frames} frames",
        gpu.info()
    );
    let mut over = Over {
        latency: Vec::new(),
        gpu: Vec::new(),
    };
    for (name, effect) in configurations {
        let chain = EffectChain::new([effect]);
        for _ in 0..5 {
            let ticket = gpu.submit(&chain, RenderScale::UNIT).expect("slot free");
            gpu.finish(&ticket, &mut out).expect("warm-up runs");
        }
        let mut latency = Vec::new();
        let mut passes = Vec::new();
        for _ in 0..frames {
            let ticket = gpu.submit(&chain, RenderScale::UNIT).expect("slot free");
            let timing = gpu.finish(&ticket, &mut out).expect("the pass runs");
            latency.push(timing.readback);
            passes.extend(timing.gpu);
        }
        let latency = summary(latency);
        let passes = summary(passes);
        println!(
            "{name}: GPU pass p95 {:.3} ms; pass + readback p50 {:.3} / p95 {:.3} / max {:.3} ms",
            passes.p95, latency.p50, latency.p95, latency.max
        );
        if latency.p95 > BUDGET_MS {
            over.latency.push(format!("{name} {:.2} ms", latency.p95));
        }
        if passes.p95 > BUDGET_MS {
            over.gpu.push(format!("{name} {:.2} ms", passes.p95));
        }
    }
    if !gpu.has_timestamps() {
        println!("the adapter has no timestamps, so the GPU's time is not measured");
    }
    over
}

/// Every run holds the GPU's own time for each pass to the budget. The time
/// until the pixels are in CPU memory also counts the host's mapping,
/// copying and scheduling, which a debug build, coverage instrumentation or
/// a busy machine stretch whatever the GPU does; the release benchmark below
/// holds that.
#[test]
fn effect_passes_take_the_gpu_under_the_1440p_budget() {
    let mut gpu = renderer();
    let over = measure(&mut gpu);
    if gpu.info().device_type == "DiscreteGpu" {
        assert!(
            over.gpu.is_empty(),
            "GPU time over {BUDGET_MS} ms at 1440p: {:?}",
            over.gpu
        );
    }
}

#[test]
#[ignore = "run with --release --ignored --nocapture on a discrete GPU"]
fn effect_passes_meet_the_1440p_budget() {
    let mut gpu = renderer();
    let over = measure(&mut gpu);
    if gpu.info().device_type == "DiscreteGpu" {
        assert!(
            over.latency.is_empty(),
            "over {BUDGET_MS} ms at 1440p: {:?}",
            over.latency
        );
    }
}
