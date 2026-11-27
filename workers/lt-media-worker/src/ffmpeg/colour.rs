//! Colour the worker converts itself: HDR (PQ, HLG) and wide-gamut SDR
//! pictures into 8-bit sRGB, from the 16-bit non-linear RGB libswscale makes
//! of them.
//!
//! The pipeline per pixel is: undo the transfer curve (a table per code
//! value), map BT.2020 primaries to BT.709 in linear light, bring the
//! brightest channel into SDR with a tone curve while keeping the ratios
//! between channels (so hues do not shift), clip, and encode with the sRGB
//! curve (another table). SDR white is BT.2408's reference white, 203 cd/m².
//! Every step is plain arithmetic, so it is tested here without FFmpeg.

use lt_format_api::stream::{ColourInfo, DynamicRange, HdrMetadata, PRIMARIES_BT2020, ToneMap};

/// The HDR signal level SDR white maps to (ITU-R BT.2408).
pub const REFERENCE_WHITE_NITS: f32 = 203.0;

/// The peak assumed when a PQ track carries no metadata: the usual HDR10
/// mastering display.
const DEFAULT_PQ_PEAK_NITS: f32 = 1000.0;

/// HLG's nominal display peak, at which its system gamma is 1.2.
const HLG_PEAK_NITS: f32 = 1000.0;

/// Entries of the sRGB encoding table over linear 0..=1.
const ENCODE_STEPS: usize = 16_384;

/// Entries of the tone-curve table over the square root of the brightest
/// channel relative to the peak, which spends them where the eye resolves.
const TONE_STEPS: usize = 4096;

/// BT.2020 to BT.709 primaries in linear light (ITU-R BT.2087).
const BT2020_TO_BT709: [[f32; 3]; 3] = [
    [1.660_491, -0.587_641, -0.072_850],
    [-0.124_550, 1.132_9, -0.008_349],
    [-0.018_151, -0.100_579, 1.118_73],
];

/// BT.2020 luma weights, for HLG's system gamma.
const BT2020_LUMA: [f32; 3] = [0.2627, 0.6780, 0.0593];

const PQ_M1: f32 = 2610.0 / 16384.0;
const PQ_M2: f32 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f32 = 3424.0 / 4096.0;
const PQ_C2: f32 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f32 = 2392.0 / 4096.0 * 32.0;

const HLG_A: f32 = 0.178_832_77;
const HLG_B: f32 = 0.284_668_92;
const HLG_C: f32 = 0.559_910_7;

/// SMPTE ST 2084: a PQ signal in 0..=1 to cd/m².
#[must_use]
pub fn pq_to_nits(signal: f32) -> f32 {
    let p = signal.clamp(0.0, 1.0).powf(1.0 / PQ_M2);
    let ratio = (p - PQ_C1).max(0.0) / (PQ_C2 - PQ_C3 * p);
    10_000.0 * ratio.powf(1.0 / PQ_M1)
}

/// SMPTE ST 2084 inverse: cd/m² to a PQ signal in 0..=1.
#[must_use]
pub fn nits_to_pq(nits: f32) -> f32 {
    let y = (nits / 10_000.0).clamp(0.0, 1.0).powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * y) / (1.0 + PQ_C3 * y)).powf(PQ_M2)
}

/// ARIB STD-B67 inverse OETF: an HLG signal in 0..=1 to scene light in 0..=1.
#[must_use]
pub fn hlg_to_scene(signal: f32) -> f32 {
    let signal = signal.clamp(0.0, 1.0);
    if signal <= 0.5 {
        signal * signal / 3.0
    } else {
        (((signal - HLG_C) / HLG_A).exp() + HLG_B) / 12.0
    }
}

/// IEC 61966-2-1: linear light in 0..=1 to the sRGB signal.
#[must_use]
pub fn linear_to_srgb(linear: f32) -> f32 {
    let linear = linear.clamp(0.0, 1.0);
    if linear <= 0.003_130_8 {
        12.92 * linear
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    }
}

/// John Hable's filmic curve, before normalisation.
fn hable(x: f32) -> f32 {
    const A: f32 = 0.15;
    const B: f32 = 0.50;
    const C: f32 = 0.10;
    const D: f32 = 0.20;
    const E: f32 = 0.02;
    const F: f32 = 0.30;
    (x * (A * x + C * B) + D * E) / (x * (A * x + B) + D * F) - E / F
}

/// The ITU-R BT.2390 EETF on PQ signals, mapping a source whose peak is
/// `source_peak` (a PQ signal) to one whose peak is `target_peak`, with no
/// black level lift.
fn bt2390(signal: f32, source_peak: f32, target_peak: f32) -> f32 {
    if source_peak <= target_peak {
        return signal;
    }
    let e1 = (signal / source_peak).clamp(0.0, 1.0);
    let max_lum = target_peak / source_peak;
    let knee = (1.5 * max_lum - 0.5).max(0.0);
    let e2 = if e1 < knee {
        e1
    } else {
        let t = (e1 - knee) / (1.0 - knee);
        let (t2, t3) = (t * t, t * t * t);
        (2.0 * t3 - 3.0 * t2 + 1.0) * knee
            + (t3 - 2.0 * t2 + t) * (1.0 - knee)
            + (-2.0 * t3 + 3.0 * t2) * max_lum
    };
    e2 * source_peak
}

/// The tone curve: light relative to SDR white (0..=`peak`) to SDR light
/// (0..=1).
fn tone(curve: ToneMap, light: f32, peak: f32) -> f32 {
    let light = light.clamp(0.0, peak);
    let mapped = match curve {
        ToneMap::Clip => light,
        ToneMap::Hable => hable(light) / hable(peak),
        ToneMap::Bt2390 => {
            let signal = nits_to_pq(light * REFERENCE_WHITE_NITS);
            let mapped = bt2390(
                signal,
                nits_to_pq(peak * REFERENCE_WHITE_NITS),
                nits_to_pq(REFERENCE_WHITE_NITS),
            );
            pq_to_nits(mapped) / REFERENCE_WHITE_NITS
        }
    };
    mapped.clamp(0.0, 1.0)
}

/// How a code value becomes linear light.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Transfer {
    /// PQ, in units of SDR white.
    Pq,
    /// HLG scene light; the system gamma follows per pixel.
    Hlg,
    /// A BT.1886 display gamma of 2.4.
    Gamma,
}

/// The tone curve in force and the peak it maps from, in units of SDR white.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Curve {
    kind: ToneMap,
    peak: f32,
}

/// A conversion of 16-bit non-linear RGB into 8-bit sRGB BGRA.
pub struct ColourMap {
    transfer: Transfer,
    /// Code value to linear light.
    linear: Vec<f32>,
    gamut: Option<[[f32; 3]; 3]>,
    curve: Option<Curve>,
    /// Per square root of (brightest channel / peak): the factor that brings
    /// the pixel into SDR.
    gain: Vec<f32>,
    /// Linear light to the sRGB byte.
    encode: Vec<u8>,
}

impl std::fmt::Debug for ColourMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ColourMap")
            .field("transfer", &self.transfer)
            .field("gamut", &self.gamut.is_some())
            .field("curve", &self.curve)
            .finish_non_exhaustive()
    }
}

/// The peak light of an HDR track in units of SDR white: its content light
/// level, else its mastering display, else the format's convention.
#[must_use]
pub fn peak_of(range: DynamicRange, hdr: Option<&HdrMetadata>) -> f32 {
    let nits = match range {
        DynamicRange::Sdr => REFERENCE_WHITE_NITS,
        DynamicRange::Hlg => HLG_PEAK_NITS,
        DynamicRange::Pq => hdr
            .and_then(|hdr| hdr.max_cll.or(hdr.mastering_max_nits))
            .filter(|nits| *nits > 0)
            .map_or(DEFAULT_PQ_PEAK_NITS, |nits| {
                // Light levels are whole cd/m² far below f32's exact range.
                #[expect(clippy::cast_precision_loss)]
                let nits = nits.min(10_000) as f32;
                nits
            }),
    };
    (nits / REFERENCE_WHITE_NITS).max(1.0)
}

impl ColourMap {
    /// The conversion `colour` needs to become sRGB with `curve`, or `None`
    /// when libswscale's matrix alone is right: SDR in BT.709-like primaries.
    #[must_use]
    pub fn for_srgb(colour: ColourInfo, hdr: Option<&HdrMetadata>, curve: ToneMap) -> Option<Self> {
        let range = colour.dynamic_range();
        let wide = colour.primaries == PRIMARIES_BT2020;
        let transfer = match range {
            DynamicRange::Pq => Transfer::Pq,
            DynamicRange::Hlg => Transfer::Hlg,
            DynamicRange::Sdr if wide => Transfer::Gamma,
            DynamicRange::Sdr => return None,
        };
        let peak = peak_of(range, hdr);
        let curve = (range != DynamicRange::Sdr).then_some(Curve { kind: curve, peak });
        let linear = (0..=u16::MAX)
            .map(|code| {
                let signal = f32::from(code) / f32::from(u16::MAX);
                match transfer {
                    Transfer::Pq => pq_to_nits(signal) / REFERENCE_WHITE_NITS,
                    Transfer::Hlg => hlg_to_scene(signal),
                    Transfer::Gamma => signal.powf(2.4),
                }
            })
            .collect();
        let gain = match curve {
            None => Vec::new(),
            Some(Curve { kind, peak }) => (0..TONE_STEPS)
                .map(|step| {
                    // A table index is far below f32's exact integer range.
                    #[expect(clippy::cast_precision_loss)]
                    let root = step as f32 / (TONE_STEPS - 1) as f32;
                    let light = root * root * peak;
                    if light <= 0.0 {
                        1.0
                    } else {
                        tone(kind, light, peak) / light
                    }
                })
                .collect(),
        };
        let encode = (0..ENCODE_STEPS)
            .map(|step| {
                #[expect(clippy::cast_precision_loss)]
                let linear = step as f32 / (ENCODE_STEPS - 1) as f32;
                // The product is within 0..=255.5 before truncation.
                #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let byte = (linear_to_srgb(linear) * 255.0 + 0.5) as u8;
                byte
            })
            .collect();
        Some(Self {
            transfer,
            linear,
            gamut: wide.then_some(BT2020_TO_BT709),
            curve,
            gain,
            encode,
        })
    }

    /// The tone curve applied, if the source is HDR.
    #[must_use]
    pub fn tone_map(&self) -> Option<ToneMap> {
        self.curve.map(|curve| curve.kind)
    }

    fn encode(&self, linear: f32) -> u8 {
        // Within 0..ENCODE_STEPS after the clamp.
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let step = (linear.clamp(0.0, 1.0) * (ENCODE_STEPS - 1) as f32 + 0.5) as usize;
        self.encode[step.min(ENCODE_STEPS - 1)]
    }

    /// Converts one pixel of 16-bit non-linear RGB into BGRA.
    #[must_use]
    pub fn pixel(&self, rgb: [u16; 3]) -> [u8; 4] {
        let mut light = rgb.map(|code| self.linear[usize::from(code)]);
        if self.transfer == Transfer::Hlg {
            // The HLG OOTF: display light is the scene light scaled by the
            // scene luminance to the power of the system gamma less one.
            let luma: f32 = light.iter().zip(BT2020_LUMA).map(|(c, w)| c * w).sum();
            let factor = HLG_PEAK_NITS / REFERENCE_WHITE_NITS * luma.max(1e-6).powf(0.2);
            light = light.map(|channel| channel * factor);
        }
        if let Some(matrix) = self.gamut {
            light = matrix
                .map(|row| (row[0] * light[0] + row[1] * light[1] + row[2] * light[2]).max(0.0));
        }
        if let Some(Curve { peak, .. }) = self.curve {
            let brightest = light[0].max(light[1]).max(light[2]).min(peak);
            // Within 0..TONE_STEPS after the clamp above.
            #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let step = ((brightest / peak).sqrt() * (TONE_STEPS - 1) as f32 + 0.5) as usize;
            let gain = self.gain[step.min(TONE_STEPS - 1)];
            light = light.map(|channel| channel * gain);
        }
        [
            self.encode(light[2]),
            self.encode(light[1]),
            self.encode(light[0]),
            255,
        ]
    }

    /// Converts `width` pixels of interleaved little-endian 16-bit RGB
    /// (libswscale's `rgb48le`) into BGRA.
    pub fn row(&self, rgb48le: &[u8], bgra: &mut [u8], width: usize) {
        for (source, target) in rgb48le
            .as_chunks::<6>()
            .0
            .iter()
            .zip(bgra.as_chunks_mut::<4>().0)
            .take(width)
        {
            let [r0, r1, g0, g1, b0, b1] = *source;
            *target = self.pixel([
                u16::from_le_bytes([r0, r1]),
                u16::from_le_bytes([g0, g1]),
                u16::from_le_bytes([b0, b1]),
            ]);
        }
    }
}

#[cfg(test)]
mod tests {
    use lt_format_api::stream::{TRANSFER_HLG, TRANSFER_PQ};

    use super::*;

    fn close(a: f32, b: f32, tolerance: f32) -> bool {
        (a - b).abs() <= tolerance
    }

    #[test]
    fn the_pq_curve_matches_its_published_anchors() {
        assert!(close(pq_to_nits(0.0), 0.0, 1e-3));
        assert!(close(pq_to_nits(1.0), 10_000.0, 1.0));
        // ST 2084 puts 100 cd/m² at a signal of about 0.508 and 1000 cd/m²
        // at about 0.752.
        assert!(close(nits_to_pq(100.0), 0.508, 0.002));
        assert!(close(nits_to_pq(1000.0), 0.752, 0.002));
        for nits in [0.5, 10.0, 203.0, 4000.0] {
            assert!(close(pq_to_nits(nits_to_pq(nits)), nits, nits * 1e-3));
        }
    }

    #[test]
    fn hlg_and_srgb_curves_are_continuous_at_their_joins() {
        assert!(close(hlg_to_scene(0.5), 1.0 / 12.0, 1e-6));
        assert!(close(hlg_to_scene(0.500_001), 1.0 / 12.0, 1e-4));
        assert!(close(hlg_to_scene(1.0), 1.0, 1e-3));
        assert!(close(linear_to_srgb(0.003_130_8), 0.040_45, 1e-4));
        assert!(close(linear_to_srgb(1.0), 1.0, 1e-6));
        assert!(close(linear_to_srgb(-1.0), 0.0, 1e-6));
    }

    #[test]
    fn every_curve_is_monotonic_and_keeps_its_ends() {
        for curve in [ToneMap::Bt2390, ToneMap::Hable, ToneMap::Clip] {
            let peak = 1000.0 / REFERENCE_WHITE_NITS;
            let mut last = -1.0;
            for step in 0..=200 {
                let light = peak * step as f32 / 200.0;
                let mapped = tone(curve, light, peak);
                assert!(mapped >= last - 1e-5, "{curve:?} at {light}");
                assert!((0.0..=1.0).contains(&mapped));
                last = mapped;
            }
            assert!(close(tone(curve, 0.0, peak), 0.0, 1e-4), "{curve:?}");
            assert!(close(tone(curve, peak, peak), 1.0, 1e-3), "{curve:?}");
        }
        // BT.2390 leaves dark content alone and only rolls off highlights.
        let peak = 1000.0 / REFERENCE_WHITE_NITS;
        assert!(close(tone(ToneMap::Bt2390, 0.1, peak), 0.1, 0.01));
        assert!(tone(ToneMap::Bt2390, 1.0, peak) < 1.0);
        // A source no brighter than SDR passes unchanged.
        assert!(close(bt2390(0.25, 0.3, 0.5), 0.25, 1e-6));
    }

    fn pq(primaries: u8) -> ColourInfo {
        ColourInfo {
            primaries,
            transfer: TRANSFER_PQ,
            matrix: 9,
            full_range: false,
        }
    }

    // The PQ signal is within 0..=1, so the code is within 0..=65535.
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn code(nits: f32) -> u16 {
        (nits_to_pq(nits) * 65535.0).round() as u16
    }

    #[test]
    fn sdr_in_bt709_needs_no_map_and_wide_or_hdr_pictures_do() {
        let sdr = ColourInfo {
            primaries: 1,
            transfer: 1,
            matrix: 1,
            full_range: false,
        };
        assert!(ColourMap::for_srgb(sdr, None, ToneMap::Bt2390).is_none());
        let wide = ColourInfo {
            primaries: PRIMARIES_BT2020,
            ..sdr
        };
        let wide = ColourMap::for_srgb(wide, None, ToneMap::Bt2390).unwrap();
        assert_eq!(wide.tone_map(), None);
        assert_eq!(wide.pixel([65535; 3]), [255, 255, 255, 255]);
        assert_eq!(wide.pixel([0; 3]), [0, 0, 0, 255]);
        let hdr = ColourMap::for_srgb(pq(PRIMARIES_BT2020), None, ToneMap::Hable).unwrap();
        assert_eq!(hdr.tone_map(), Some(ToneMap::Hable));
        assert!(format!("{hdr:?}").contains("Pq"));
    }

    #[test]
    fn hdr_grey_ramps_stay_grey_monotonic_and_inside_sdr() {
        for curve in [ToneMap::Bt2390, ToneMap::Hable, ToneMap::Clip] {
            let map = ColourMap::for_srgb(pq(PRIMARIES_BT2020), None, curve).unwrap();
            let mut last = 0;
            for nits in [0.0, 1.0, 10.0, 50.0, 100.0, 203.0, 400.0, 1000.0, 4000.0] {
                let [b, g, r, a] = map.pixel([code(nits); 3]);
                assert_eq!((b, g, a), (r, r, 255), "{curve:?} grey at {nits}");
                assert!(r >= last, "{curve:?} at {nits}");
                last = r;
            }
            assert_eq!(map.pixel([0; 3]), [0, 0, 0, 255]);
            assert!(
                last >= 250,
                "{curve:?} peak white reaches SDR white: {last}"
            );
        }
        // Reference white is bright but not clipped under BT.2390.
        let map = ColourMap::for_srgb(pq(PRIMARIES_BT2020), None, ToneMap::Bt2390).unwrap();
        let [_, _, white, _] = map.pixel([code(203.0); 3]);
        assert!((200..255).contains(&white), "{white}");
    }

    #[test]
    fn a_saturated_bt2020_red_maps_to_bt709_red_without_a_hue_shift() {
        let map = ColourMap::for_srgb(pq(PRIMARIES_BT2020), None, ToneMap::Bt2390).unwrap();
        let [b, g, r, _] = map.pixel([code(100.0), 0, 0]);
        assert!(r > 150 && g == 0 && b == 0, "{r} {g} {b}");
        let [b, g, r, _] = map.pixel([0, code(100.0), 0]);
        assert!(g > 150 && r == 0 && b < 60, "{r} {g} {b}");
    }

    #[test]
    fn hlg_maps_its_nominal_peak_to_sdr_white() {
        let hlg = ColourInfo {
            primaries: PRIMARIES_BT2020,
            transfer: TRANSFER_HLG,
            matrix: 9,
            full_range: false,
        };
        let map = ColourMap::for_srgb(hlg, None, ToneMap::Bt2390).unwrap();
        assert_eq!(map.tone_map(), Some(ToneMap::Bt2390));
        assert_eq!(map.pixel([65535; 3])[2], 255);
        let mid = map.pixel([32768; 3])[2];
        assert!((60..250).contains(&mid), "{mid}");
        assert_eq!(map.pixel([0; 3]), [0, 0, 0, 255]);
    }

    #[test]
    fn the_peak_comes_from_content_light_then_mastering_then_convention() {
        let hdr = |max_cll, mastering_max_nits| HdrMetadata {
            max_cll,
            mastering_max_nits,
            ..HdrMetadata::default()
        };
        let units = |nits: f32| nits / REFERENCE_WHITE_NITS;
        assert_eq!(
            peak_of(DynamicRange::Pq, Some(&hdr(Some(600), Some(4000)))),
            units(600.0)
        );
        assert_eq!(
            peak_of(DynamicRange::Pq, Some(&hdr(None, Some(4000)))),
            units(4000.0)
        );
        assert_eq!(peak_of(DynamicRange::Pq, None), units(1000.0));
        assert_eq!(
            peak_of(DynamicRange::Pq, Some(&hdr(Some(0), None))),
            units(1000.0)
        );
        assert_eq!(
            peak_of(DynamicRange::Pq, Some(&hdr(Some(50_000), None))),
            units(10_000.0)
        );
        assert_eq!(peak_of(DynamicRange::Pq, Some(&hdr(Some(100), None))), 1.0);
        assert_eq!(peak_of(DynamicRange::Hlg, None), units(1000.0));
        assert_eq!(peak_of(DynamicRange::Sdr, None), 1.0);
    }

    #[test]
    fn rows_convert_pixel_by_pixel_and_leave_padding() {
        let map = ColourMap::for_srgb(pq(PRIMARIES_BT2020), None, ToneMap::Clip).unwrap();
        let rgb = [0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 255, 255];
        let mut bgra = [7_u8; 12];
        map.row(&rgb, &mut bgra, 2);
        assert_eq!(&bgra[..4], &[0, 0, 0, 255]);
        assert_eq!(&bgra[4..8], &[255, 255, 255, 255]);
        assert_eq!(&bgra[8..], &[7; 4]);
    }
}
