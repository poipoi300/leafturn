//! Pixel goldens and edge cases for every effect.
//!
//! The goldens come from an independent `float32` NumPy port of RFC 0178's
//! formulas, written from the upstream shaders rather than from this code,
//! run on the 7 × 5 image [`sample`] draws: odd sides, every alpha from
//! transparent to opaque, and colour hidden under transparent pixels. Each
//! pixel is written `bbggrraa`.

use std::num::NonZeroUsize;

use lt_core::effect::{
    Argb, Bloom, Blur, ColorSelect, ColorTone, Colorize, Effect, EffectChain, EffectStack,
    EffectType, Embossed, Hsv, Level, Magnify, Monochrome, ParamKind, ParamValue, Pixelate, Ripple,
    Sharpen, Swirl,
};
use lt_core::geom::Point;

use super::*;

const SOURCE: [&str; 5] = [
    "0d65c5ff 329ae2ff 57cfffc0 7c041c00 a13939ff c66e5640 eba373ff",
    "68760cc0 8dab2900 b2e046ff d7156340 fc4a80ff 217f9dff 46b4baff",
    "c38753ff e8bc7040 0df18dff 3226aaff 575bc7ff 7c90e4c0 a1c50100",
    "1e989aff 43cdb7ff 6802d4ff 8d37f1c0 b26c0e00 d7a12bff fcd64840",
    "79a9e1ff 9edefec0 c3131b00 e84838ff 0d7d5540 32b272ff 57e78fff",
];

fn one_thread() -> NonZeroUsize {
    NonZeroUsize::MIN
}

fn threads(count: usize) -> NonZeroUsize {
    NonZeroUsize::new(count).expect("a positive thread count")
}

/// The test image: colours from a hash of the position, alphas cycling
/// through opaque, partial and transparent.
fn sample(width: u32, height: u32) -> Bgra8Image {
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

/// An image from rows of `bbggrraa` hex pixels.
fn golden(rows: &[&str]) -> Bgra8Image {
    let pixels: Vec<Vec<[u8; 4]>> = rows
        .iter()
        .map(|row| {
            row.split(' ')
                .map(|hex| {
                    let value = u32::from_str_radix(hex, 16).expect("hex pixel");
                    value.to_be_bytes()
                })
                .collect()
        })
        .collect();
    let height = u32::try_from(pixels.len()).expect("few rows");
    let width = u32::try_from(pixels[0].len()).expect("few columns");
    Bgra8Image::from_fn(width, height, |x, y| {
        pixels[usize::try_from(y).expect("row")][usize::try_from(x).expect("column")]
    })
}

fn hex_rows(image: &Bgra8Image) -> Vec<String> {
    (0..image.height())
        .map(|y| {
            (0..image.width())
                .map(|x| {
                    let p = image.pixel(x, y);
                    format!("{:02x}{:02x}{:02x}{:02x}", p[0], p[1], p[2], p[3])
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn run(effect: &Effect, image: &Bgra8Image, scale: RenderScale) -> Bgra8Image {
    let pass = prepare(effect, image.width(), image.height(), scale);
    render(&pass, image, one_thread())
}

/// Asserts that NeeView's stored `EffectType` value `upstream` selects
/// `effect`'s kind, and that the effect turns the sample into `expected`.
fn assert_golden(upstream: i64, effect: &Effect, expected: &[&str]) {
    assert_eq!(
        EffectType::from_upstream(upstream),
        Some(effect.kind()),
        "upstream value {upstream} selects {:?}",
        effect.kind()
    );
    let image = sample(7, 5);
    let out = run(effect, &image, RenderScale::UNIT);
    assert_eq!(
        hex_rows(&out),
        hex_rows(&golden(expected)),
        "{:?} drifted from its golden",
        effect.kind()
    );
}

fn centre() -> Point {
    Point::new(0.5, 0.5)
}

#[test]
fn the_sample_image_is_the_one_the_goldens_were_made_from() {
    assert_eq!(hex_rows(&sample(7, 5)), hex_rows(&golden(&SOURCE)));
}

#[test]
fn level_effect_matches_golden() {
    let level = Level {
        black: 0.1,
        white: 0.9,
        center: 0.4,
        minimum: 0.05,
        maximum: 0.95,
    };
    assert_golden(
        1,
        &Effect::Level(level),
        &[
            "0d8cdaff 36baf0ff 75e1f2c0 a30d1100 bf4242ff db997340 f2c09cff",
            "919f0dc0 b0c62700 ccee58ff e70d8940 f25fa6ff 19a5bcff 58cdd2ff",
            "d8ab6eff f2d39a40 0df2b0ff 3622c6ff 757bdbff a3b2f1c0 bfda0d00",
            "14b8baff 53e0cfff 910de5ff b03ff2c0 cc970d00 e7bf2aff f2e75b40",
            "a1c5efff bdedf2c0 d80d0f00 f25b40ff 0da47140 36cc9cff 75f2b1ff",
        ],
    );
}

#[test]
fn hsv_effect_matches_golden() {
    let hsv = Hsv {
        hue: 200.0,
        saturation: -0.3,
        value: 0.4,
    };
    assert_golden(
        2,
        &Effect::Hsv(hsv),
        &[
            "d7654aff ec756bff ff898fc0 30955f00 65b99dff 82d8ce40 9cedf2ff",
            "35478fc0 5b65c200 7a7eebff 54e47a40 80fdadff b5515aff ce748dff",
            "80cad5ff 99d6f040 f653d1ff c1a758ff d8b983ff eec6a2c0 4158d700",
            "b24e6eff dd75a8ff cae245ff e5f671c0 47a9c700 65b7e4ff 7fc4fd40",
            "ecaf9fff febbbbc0 4fd5a200 71f0d1ff 96387940 c763b7ff f087eaff",
        ],
    );
}

#[test]
fn color_select_effect_matches_golden() {
    let select = ColorSelect {
        hue: 200.0,
        range: 0.3,
        curve: 0.05,
    };
    assert_golden(
        3,
        &Effect::ColorSelect(select),
        &[
            "c5c5c5ff e2e2e2ff ffffffc0 7c041c00 a13939ff c66e5640 eba373ff",
            "68760cc0 8dab2900 b2e046ff d789a840 fc6190ff 9d9d9dff bababaff",
            "c38753ff e8bc7040 f1f1f1ff aaaaaaff c7c7c7ff e4e4e4c0 a1c50100",
            "9a9a9aff cdcdcdff d4d4d4ff f1f1f1c0 b26c0e00 d7a12bff fcd64840",
            "e1e1e1ff fefefec0 c3131b00 e84838ff 7d7d7d40 b2b2b2ff e7e7e7ff",
        ],
    );
}

#[test]
fn colorize_effect_matches_golden() {
    let colorize = Colorize {
        luminance_weight: 0.5,
        ..Colorize::default()
    };
    assert_golden(
        4,
        &Effect::Colorize(colorize),
        &[
            "99388eff 7980e2ff b1d8ecc0 0c090b00 4f1b39ff 9e338540 7478e0ff",
            "932464c0 7b5ec600 96b4e7ff 37172940 9e256bff 8c49a6ff 8697e4ff",
            "8a4baaff 889be440 a8d3ebff 531c3cff 9b368aff 777de1c0 6f6edf00",
            "7961cbff 99b9e8ff 3b182cfe a4266fc0 90246200 7d5cc3ff 95b1e740",
            "8a9fe5ff cde4eec0 1d0f1700 6f204eff a12f7f40 7173e0ff a7d0eaff",
        ],
    );
}

#[test]
fn blur_effect_matches_golden() {
    assert_golden(
        5,
        &Effect::Blur(Blur { radius: 2.0 }),
        &[
            "2574ae91 3b9acda1 65c1c986 9a778252 ad465490 9b747184 b7a0838c",
            "667b548f 6caa7f7f 7ec67bb1 966a8197 a85388d2 677d9dd3 64a4a7a2",
            "908f60a5 74af8298 49a295d4 5455aad5 755bb1ce 7b86aab7 75a4a552",
            "53a3a1c0 59a6b7d3 6159becd 7c3db7b7 836b9180 9ea261af a1c26565",
            "6aafd49a 79bcdf95 9763ae65 bf456787 767c5f66 5ab569a3 61d67e8b",
        ],
    );
}

#[test]
fn bloom_effect_matches_golden() {
    let bloom = Bloom {
        base_intensity: 0.8,
        base_saturation: 1.5,
        bloom_intensity: 1.25,
        bloom_saturation: 0.5,
        threshold: 0.3,
    };
    assert_golden(
        6,
        &Effect::Bloom(bloom),
        &[
            "1279e4ff 4dc8f8fe 5eddffe4 00000000 c33030ff bc553942 facd97fe",
            "546900e2 00000000 def862fe d3005446 ff469aff 289ec1ff 5fdfe3fe",
            "e2a65aff e1a9473c 45fec4ff 3326d0ff 5f66e4ff 7a94ebdf 00000000",
            "2ec0c2fe 65f1e4ff 860ff3ff 9030f5e2 00000000 f1c939ff fbca113b",
            "a8d8f9ff b2eafee6 00000000 fb412fff 00693b43 41d892fe 7efbc4ff",
        ],
    );
}

#[test]
fn monochrome_effect_matches_golden() {
    let mono = Monochrome {
        color: Argb::new(0xC0, 0xFF, 0x80, 0x40),
    };
    assert_golden(
        7,
        &Effect::Monochrome(mono),
        &[
            "2850a0c0 376ddac0 458bff91 08102000 172e5bc0 254b9530 3468d0c0",
            "1c387091 2b56ab00 3a73e5c0 162c5730 254992c0 2a54a7c0 3971e1c0",
            "2a54a7c0 3971e230 3e7cf7c0 1a3569c0 2952a3c0 386fde91 2d59b200",
            "2e5db9c0 3d7af3c0 193365c0 2850a091 1d3a7400 2c58afc0 3b75e930",
            "3c78f0c0 4b96ff91 0e1b3600 1c3971c0 22438630 3060c0c0 3f7efbc0",
        ],
    );
}

#[test]
fn color_tone_effect_matches_golden() {
    assert_golden(
        8,
        &Effect::ColorTone(ColorTone::default()),
        &[
            "3a8994ff 53a7b5ff 6bc4d5c0 18492c00 30664cff 48836d40 61a18dff",
            "317b4bc0 49986c00 61b58cff 355c5540 4d7a75ff 3e918cff 56aeadff",
            "4e8e74ff 66ac9440 57c3acff 2b6a74ff 438795ff 5ba4b5c0 4d9f6400",
            "449c93ff 5cb9b4ff 30607cff 487d9dc0 3a784b00 52956cff 6ab38c40",
            "61afbcff 79cdddc0 27513300 3f6f54ff 30856b40 48a38bff 60c0acff",
        ],
    );
}

#[test]
fn sharpen_effect_matches_golden() {
    let sharpen = Sharpen {
        amount: 4.0,
        height: 2.0,
    };
    assert_golden(
        9,
        &Effect::Sharpen(sharpen),
        &[
            "0863cbff 319debff 55d7ffc0 00000000 9b3735ff b8473440 e79b6bff",
            "647b13c0 00000000 b1dc47ff bf303b40 ff4273ff 297694ff 4db8bdff",
            "cc8950ff ff854640 10fa7fff 2c2da1ff 5e5accff 7995f9c0 00000000",
            "1f9493ff 3dd1adff 6615daff 8b36ffc0 00000000 d59b2cff ffc93740",
            "75a8e0ff a4edffc0 00000000 e3453cff 35604540 34a668ff 54dd88ff",
        ],
    );
}

#[test]
fn embossed_effect_matches_golden() {
    let emboss = Embossed {
        amount: 3.0,
        height: 5.0,
        ..Embossed::default()
    };
    assert_golden(
        10,
        &Effect::Embossed(emboss),
        &[
            "7c7c7cff 6a6a6aff 555555c0 00000000 909090ff a4a4a440 a1a1a1ff",
            "717171c0 00000000 868686ff 89898940 a5a5a5ff 9c9c9cff 707070ff",
            "7b7b7bff a9a9a940 868686ff 878787ff 757575ff 5d5d5dc0 00000000",
            "959595ff 8e8e8eff 555555ff 646464c0 00000000 8a8a8aff 8b8b8b40",
            "858585ff 525252c0 00000000 818181ff 8f8f8f40 a7a7a7ff a0a0a0ff",
        ],
    );
}

#[test]
fn pixelate_effect_matches_golden() {
    assert_golden(
        11,
        &Effect::Pixelate(Pixelate::default()),
        &[
            "a5da5a86 a5da5a86 a5da5a86 a5da5a86 3c99a9f8 3c99a9f8 3c99a9f8",
            "a5da5a86 a5da5a86 a5da5a86 a5da5a86 3c99a9f8 3c99a9f8 3c99a9f8",
            "a5da5a86 a5da5a86 a5da5a86 a5da5a86 3c99a9f8 3c99a9f8 3c99a9f8",
            "80ace682 80ace682 5bc875eb 5bc875eb 5bc875eb 5bc875eb 62e68ad6",
            "80ace682 80ace682 5bc875eb 5bc875eb 5bc875eb 5bc875eb 62e68ad6",
        ],
    );
}

#[test]
fn magnify_effect_matches_golden() {
    assert_golden(
        12,
        &Effect::Magnify(Magnify::default()),
        &[
            "0d65c5ff 329ae2ff 57cfffc0 00000000 a13939ff c66e5640 eba373ff",
            "68760cc0 acde4f2b 65aa75d0 53239ca0 98439dd0 46789dfb 46b4baff",
            "c38753ff 2bea89b5 208c9cff 3226aaff 4541b9ff 636cd0e7 00000000",
            "1e989aff 4bafbaf3 4c52bfef 592dc8e0 5c40cb9f d09f38d7 fcd64840",
            "79a9e1ff 9edefec0 00000000 e84838ff 0d7d5540 32b272ff 57e78fff",
        ],
    );
}

#[test]
fn ripple_effect_matches_golden() {
    assert_golden(
        13,
        &Effect::Ripple(Ripple::default()),
        &[
            "0a519eff 2c7fb5e2 43a1cac5 00000000 812e2ef1 7a514e65 bc825cff",
            "575f0cae 8ab9433f 89bc5ace 6d1b7b6e ae4568f8 476183fa 358b92f7",
            "9c6c42ff ab824e64 0ac071ff 1d5c7fff 46499fff 6373b69b 00000000",
            "1f7e7cfe 40879bee 5529b4d5 652cc3cf 8588353b a98335c7 bf9d3352",
            "6187b4ff 74adc3b5 7eb2cb0e c43d2fff 126e4a4e 358c55eb 46b972ff",
        ],
    );
}

#[test]
fn swirl_effect_matches_golden() {
    assert_golden(
        14,
        &Effect::Swirl(Swirl::default()),
        &[
            "6e7711c3 1f989aff 6bd2d6df 56cbc6ee 988d66f8 2987ccda ab47418d",
            "9edefe57 7fa24b78 8a85a9c7 7471b1a8 a53cbcb9 70ad8ebc 48b9f3d6",
            "279b646c 5883c0dc 7553828b 3226aaff 6b33d7bf 67c1a496 51c1eecf",
            "26a16983 4b91beb8 c3606546 5ae86fc4 6be07573 7aca9eb3 a7423ea9",
            "9edefe72 57bf70f2 4aaebd49 3c8598cb 4e7f8e9e 46b4bafe fcd6483d",
        ],
    );
}

#[test]
fn scale_shrinks_blur_radius_and_pixelate_bricks() {
    let image = sample(7, 5);
    // Radius 3 at a third of the resolution blurs one pixel, whose
    // normalized kernel has negative side taps, as WPF's does.
    let blur = run(
        &Effect::Blur(Blur { radius: 3.0 }),
        &image,
        RenderScale {
            device: 1.0,
            resolution: 1.0 / 3.0,
        },
    );
    assert_eq!(
        hex_rows(&blur),
        hex_rows(&golden(&[
            "0761ccff 339be1ff 53d2ffcf 00000000 9b3735ff ff65311e f5a36fff",
            "687600d0 00000000 bfe23aff ff004220 ff477fff 0b7e9aff 3eb8c0ff",
            "d08652ff ffab4920 00ff8cff 2c16a7ff 4e5dcbff 8095fdbf 00000000",
            "0b9598ff 3cddb4ff 6f00d8ff 8f3dffbf 00000000 e4a01fff ffe23c2f",
            "7da8e4ff a8e3ffd1 00000000 ef4830ff 007d572f 26b175ff 57ea91ff",
        ]))
    );
    let pixelate = run(
        &Effect::Pixelate(Pixelate::default()),
        &image,
        RenderScale {
            device: 2.0,
            resolution: 1.0 / 3.0,
        },
    );
    assert_eq!(
        hex_rows(&pixelate),
        hex_rows(&golden(&[
            "136ecaff 42b1eee0 42b1eee0 57cfff20 a33c3adf e4986da0 e4986da0",
            "5f7521a7 a5da5a86 c4715a5b d45180fd d45180fd 3c99a9f8 52b3b5ff",
            "bd884ed8 45e6819c 45e6819c 334aa1ec 6b60c2f6 6993d573 6993d573",
            "3c9d94fa 5276bfef 7332ddd3 957f804c 957f804c d4a94495 fcd64835",
            "6aadd5f7 80ace682 80ace682 d4425dd2 31965c54 5bc875eb 5bc875eb",
        ]))
    );
}

#[test]
fn blur_weights_follow_wpf() {
    assert_eq!(blur_weights(0), vec![1.0]);
    // Bits from the NumPy port of `CalculateSamplingWeights`.
    let bits: Vec<u32> = blur_weights(3).iter().map(|w| w.to_bits()).collect();
    assert_eq!(bits, [0x3ecc_473b, 0x3e77_d14f, 0x3d5d_4e2c, 0x3b92_7d5e]);
    for radius in [1, 2, 5, 37, 100] {
        let weights = blur_weights(radius);
        assert_eq!(weights.len(), usize::try_from(radius).expect("small") + 1);
        let total: f64 = weights
            .iter()
            .enumerate()
            .map(|(tap, &w)| f64::from(w) * if tap == 0 { 1.0 } else { 2.0 })
            .sum();
        assert!(
            (total - 1.0).abs() < 1e-5,
            "radius {radius} sums to {total}"
        );
    }
    assert_eq!(blur_weights(500), blur_weights(MAX_BLUR_RADIUS));
}

#[test]
fn blur_radius_truncates_scales_and_caps_like_wpf() {
    let scale = |device, resolution| RenderScale { device, resolution };
    assert_eq!(blur_radius(5.0, RenderScale::UNIT), 5);
    assert_eq!(blur_radius(5.99, RenderScale::UNIT), 5);
    assert_eq!(blur_radius(5.0, scale(1.5, 1.0)), 7);
    assert_eq!(blur_radius(5.0, scale(2.0, 1.0 / 3.0)), 3);
    assert_eq!(blur_radius(100.0, scale(2.0, 1.0)), MAX_BLUR_RADIUS);
    assert_eq!(blur_radius(1e12, RenderScale::UNIT), MAX_BLUR_RADIUS);
    assert_eq!(blur_radius(-3.0, RenderScale::UNIT), 0);
    assert_eq!(blur_radius(f64::NAN, RenderScale::UNIT), 0);
    assert_eq!(blur_radius(5.0, scale(f32::NAN, 1.0)), 0);
    assert_eq!(blur_radius(5.0, scale(-1.0, 1.0)), 0);
}

#[test]
fn blur_of_radius_zero_copies_the_image() {
    let image = sample(7, 5);
    for effect in [Blur { radius: 0.0 }, Blur { radius: 0.9 }] {
        assert_eq!(run(&Effect::Blur(effect), &image, RenderScale::UNIT), image);
    }
}

/// Every effect with its defaults, its parameters all at their minimums and
/// all at their maximums.
fn variants() -> Vec<Effect> {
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
    effects
}

#[test]
fn every_parameter_extreme_prepares_finite_constants() {
    for effect in variants() {
        for (width, height) in [(1, 1), (1, 9), (9, 1), (7, 5), (4000, 3)] {
            let pass = prepare(&effect, width, height, RenderScale::UNIT);
            assert!(
                pass.constants.iter().all(|c| c.is_finite())
                    && pass.size.iter().all(|c| c.is_finite())
                    && pass.weights.iter().all(|w| w.is_finite()),
                "{effect:?} on {width}x{height} prepared {pass:?}"
            );
        }
    }
}

#[test]
fn every_effect_runs_on_tiny_odd_and_empty_images() {
    let shapes = [(1, 1), (1, 7), (7, 1), (3, 5), (2, 2)];
    for effect in variants() {
        for (width, height) in shapes {
            let image = sample(width, height);
            let out = run(&effect, &image, RenderScale::UNIT);
            assert_eq!((out.width(), out.height()), (width, height), "{effect:?}");
        }
        for (width, height) in [(0, 0), (0, 4), (4, 0)] {
            let image = Bgra8Image::filled(width, height, [0; 4]);
            let pass = prepare(&effect, width, height, RenderScale::UNIT);
            let out = render(&pass, &image, one_thread());
            assert_eq!(out, image, "{effect:?} on {width}x{height}");
        }
    }
}

#[test]
fn transparent_images_stay_transparent() {
    let clear = Bgra8Image::filled(5, 3, [40, 80, 120, 0]);
    // A saturation of 0 turns colour into its grey, alpha included, so only
    // Bloom's premultiplied input keeps the hidden colour hidden.
    let greyed = [
        Bloom {
            bloom_saturation: 0.0,
            ..Bloom::default()
        },
        Bloom {
            base_saturation: 0.0,
            ..Bloom::default()
        },
    ];
    for effect in variants().into_iter().chain(greyed.map(Effect::Bloom)) {
        let out = run(&effect, &clear, RenderScale::UNIT);
        assert!(
            out.as_bytes()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 0),
            "{effect:?} made a transparent image visible"
        );
    }
}

#[test]
fn embossed_leaves_transparent_pixels_transparent_black() {
    // The shader's result is premultiplied, so the colour its relief adds to
    // the base colour must not show where nothing covers the pixel.
    let image = sample(7, 5);
    let out = run(
        &EffectType::Embossed.default_effect(),
        &image,
        RenderScale::UNIT,
    );
    let mut hidden = 0;
    for (shown, source) in out
        .as_bytes()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(image.as_bytes().as_chunks::<4>().0)
    {
        if source[3] == 0 {
            hidden += 1;
            assert_eq!(*shown, [0; 4]);
        }
    }
    assert!(hidden > 0, "the sample has transparent pixels");
}

#[test]
fn a_scale_without_a_density_counts_as_one() {
    let bad = [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    for effect in variants() {
        let unit = prepare(&effect, 9, 7, RenderScale::UNIT);
        for value in bad {
            for scale in [
                RenderScale {
                    device: value,
                    resolution: 1.0,
                },
                RenderScale {
                    device: 1.0,
                    resolution: value,
                },
            ] {
                assert_eq!(
                    prepare(&effect, 9, 7, scale),
                    unit,
                    "{effect:?} at {scale:?}"
                );
            }
        }
    }
    let real = RenderScale {
        device: 2.0,
        resolution: 0.5,
    };
    assert_eq!(real.sanitized(), real);
}

#[test]
fn splitting_rows_across_threads_changes_no_byte() {
    let image = sample(23, 17);
    for effect in variants() {
        let pass = prepare(&effect, 23, 17, RenderScale::UNIT);
        let single = render(&pass, &image, one_thread());
        for count in [2, 3, 8, 64] {
            assert_eq!(render(&pass, &image, threads(count)), single, "{effect:?}");
        }
    }
}

#[test]
#[should_panic(expected = "prepared for another size")]
fn a_pass_for_another_size_is_refused() {
    let pass = prepare(&Effect::Blur(Blur::default()), 4, 4, RenderScale::UNIT);
    let _ = render(&pass, &sample(5, 4), one_thread());
}

#[test]
fn neutral_spatial_parameters_leave_visible_pixels_alone() {
    let image = sample(9, 7);
    let visible = |img: &Bgra8Image| -> Vec<[u8; 4]> {
        img.as_bytes()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&p| if p[3] == 0 { [0; 4] } else { p })
            .collect()
    };
    for effect in [
        Effect::Sharpen(Sharpen {
            amount: 0.0,
            ..Sharpen::default()
        }),
        Effect::Swirl(Swirl {
            twist_amount: 0.0,
            ..Swirl::default()
        }),
        Effect::Magnify(Magnify {
            amount: 0.0,
            ..Magnify::default()
        }),
    ] {
        let out = run(&effect, &image, RenderScale::UNIT);
        assert_eq!(visible(&out), visible(&image), "{effect:?}");
    }
}

#[test]
fn pixelate_at_zero_still_offsets_odd_rows() {
    // Single-pixel bricks on a square image: even rows are unchanged, and
    // odd rows move one pixel left, the half-brick shift Pixelate.ps gives
    // every odd row.
    let opaque = Bgra8Image::from_fn(4, 4, |x, y| {
        [u8::try_from(x * 50 + y).expect("small"), 0, 0, 255]
    });
    let out = run(
        &Effect::Pixelate(Pixelate { pixelation: 0.0 }),
        &opaque,
        RenderScale::UNIT,
    );
    for y in 0..4 {
        for x in 0..4 {
            let from = if y % 2 == 1 { (x + 1).min(3) } else { x };
            assert_eq!(out.pixel(x, y), opaque.pixel(from, y), "({x}, {y})");
        }
    }
}

fn grey(value: u8) -> Bgra8Image {
    Bgra8Image::from_fn(3, 1, |x, _| match x {
        0 => [value, value, value, 255],
        1 => [0, 0, 0, 255],
        _ => [255, 255, 255, 255],
    })
}

#[test]
fn level_with_meeting_points_thresholds() {
    let level = |center| Level {
        black: 0.5,
        white: 0.5,
        center,
        minimum: 0.2,
        maximum: 0.8,
    };
    let out = run(
        &Effect::Level(level(0.5)),
        &Bgra8Image::from_fn(2, 1, |x, _| if x == 0 { [127; 4] } else { [128; 4] }),
        RenderScale::UNIT,
    );
    // 127/255 is below the point, 128/255 above.
    assert_eq!(out.pixel(0, 0)[..3], [51; 3]);
    assert_eq!(out.pixel(1, 0)[..3], [204; 3]);
}

#[test]
fn level_centre_at_its_ends_is_a_step() {
    let level = |center| {
        Effect::Level(Level {
            center,
            ..Level::default()
        })
    };
    // Centre 1: everything but white maps to the minimum.
    let out = run(&level(1.0), &grey(200), RenderScale::UNIT);
    assert_eq!(out.pixel(0, 0)[..3], [0; 3]);
    assert_eq!(out.pixel(2, 0)[..3], [255; 3]);
    // Centre 0: everything maps to the maximum.
    let out = run(&level(0.0), &grey(200), RenderScale::UNIT);
    assert_eq!(out.pixel(0, 0)[..3], [255; 3]);
    assert_eq!(out.pixel(1, 0)[..3], [255; 3]);
}

#[test]
fn color_select_without_curve_has_a_hard_edge() {
    // Pure red is hue 0: inside a band around hue 0, outside one at 180.
    let red = Bgra8Image::filled(1, 1, [0, 0, 255, 255]);
    let select = |hue| {
        Effect::ColorSelect(ColorSelect {
            hue,
            range: 0.2,
            curve: 0.0,
        })
    };
    assert_eq!(run(&select(0.0), &red, RenderScale::UNIT), red);
    assert_eq!(
        run(&select(180.0), &red, RenderScale::UNIT).pixel(0, 0),
        [255, 255, 255, 255],
        "fully desaturated red keeps its value"
    );
}

#[test]
fn bloom_base_intensity_fades_the_page() {
    let bloom = Bloom {
        threshold: 1.0,
        base_intensity: 0.5,
        ..Bloom::default()
    };
    let out = run(&Effect::Bloom(bloom), &grey(200), RenderScale::UNIT);
    // No bloom, and the base halves all four premultiplied channels: 200
    // at half coverage, as NeeView shows it.
    assert_eq!(out.pixel(0, 0), [200, 200, 200, 128]);
}

#[test]
fn monochrome_with_a_clear_colour_hides_everything() {
    let mono = Monochrome {
        color: Argb::new(0, 255, 255, 255),
    };
    let out = run(&Effect::Monochrome(mono), &sample(4, 3), RenderScale::UNIT);
    assert!(out.as_bytes().iter().all(|&byte| byte == 0));
}

#[test]
fn colorize_multiplies_in_the_gradient_alpha() {
    use lt_core::effect::ColorizePoint;
    let colorize = Colorize {
        points: vec![
            ColorizePoint::new(Argb::new(0, 0, 0, 0), 1.0),
            ColorizePoint::new(Argb::new(0, 255, 255, 255), 1.0),
        ],
        luminance_weight: 0.0,
    };
    let out = run(
        &Effect::Colorize(colorize),
        &sample(3, 3),
        RenderScale::UNIT,
    );
    assert!(
        out.as_bytes()
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel[3] == 0)
    );
}

#[test]
fn magnify_guards_collapsed_radii() {
    let magnify = Magnify {
        inner_radius: 0.0,
        outer_radius: 0.0,
        amount: 1.0,
        center: centre(),
    };
    let pass = prepare(&Effect::Magnify(magnify), 7, 5, RenderScale::UNIT);
    // Both radii become 0.0001; the empty ring needs no reciprocal.
    assert_eq!(pass.constants[3..6], [0.0001, 0.0001, 0.0]);
    let reversed = Magnify {
        inner_radius: 0.4,
        outer_radius: 0.1,
        ..Magnify::default()
    };
    let pass = prepare(&Effect::Magnify(reversed), 7, 5, RenderScale::UNIT);
    assert!(pass.constants[4] > pass.constants[3] && pass.constants[5].is_finite());
}

#[test]
fn ripple_and_swirl_are_defined_at_their_centre() {
    // A 1 × 1 image's only pixel centre is the effect centre.
    let image = Bgra8Image::filled(1, 1, [10, 20, 30, 255]);
    for effect in [
        Effect::Ripple(Ripple::default()),
        Effect::Swirl(Swirl::default()),
    ] {
        let out = run(&effect, &image, RenderScale::UNIT);
        assert_eq!(out.pixel(0, 0)[3], 255, "{effect:?}");
    }
}

#[test]
fn reduce_wraps_angles_into_one_turn() {
    use std::f32::consts::PI;
    for angle in [0.0f32, 1.0, -1.0, 3.0, 10.0, -50.0, 400.0] {
        let wrapped = warp::reduce(angle);
        assert!((-PI..=PI).contains(&wrapped), "{angle} -> {wrapped}");
        assert!(
            (libm::sinf(wrapped) - libm::sinf(angle)).abs() < 2e-4,
            "{angle} keeps its sine"
        );
    }
}

#[test]
fn chains_run_the_bottom_layer_first() {
    let image = sample(7, 5);
    let level = Effect::Level(Level {
        black: 0.2,
        ..Level::default()
    });
    let mono = Effect::Monochrome(Monochrome::default());
    let mut stack = EffectStack {
        enabled: true,
        ..EffectStack::default()
    };
    stack.layers[0].effect = Some(level.clone());
    assert!(stack.add());
    // The new layer is on top; NeeView applies the bottom layer first.
    stack.layers[0].effect = Some(mono.clone());
    let chain = stack.chain();
    assert_eq!(chain.passes(), [level.clone(), mono.clone()]);
    let expected = run(
        &mono,
        &run(&level, &image, RenderScale::UNIT),
        RenderScale::UNIT,
    );
    assert_eq!(
        apply_chain(&chain, &image, RenderScale::UNIT, threads(3)),
        expected
    );
    let empty = EffectChain::new([]);
    assert_eq!(
        apply_chain(&empty, &image, RenderScale::UNIT, one_thread()),
        image
    );
}

#[test]
fn prepare_sanitizes_out_of_range_parameters() {
    let wild = Effect::Blur(Blur { radius: 1e9 });
    assert_eq!(
        prepare(&wild, 9, 9, RenderScale::UNIT).weights.len(),
        usize::try_from(MAX_BLUR_RADIUS).expect("small") + 1
    );
    let nan = Effect::Swirl(Swirl {
        twist_amount: f64::NAN,
        ..Swirl::default()
    });
    assert!(
        prepare(&nan, 9, 9, RenderScale::UNIT)
            .constants
            .iter()
            .all(|c| c.is_finite())
    );
}
