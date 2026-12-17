//! Still-image and animation providers through the host's output contract.
//!
//! The pipeline is the reader's: probe the head, open the source, describe
//! it, then decode each mode the description offers into a [`FrameBuf`]
//! whose contract the host derives from that description. An animation's
//! later frames are then decoded the way the player asks for them: in
//! order, whole. Like the reader,
//! it starts a decode only when the provider's working set for it fits the
//! host's workspace, and a full decode only when the native frame fits the
//! output budget; a decompression bomb that passes both has to be stopped by
//! the provider's own limits or by the contract at `reserve`.

use lt_format_api::{
    DecodeRequest, DecodeTarget, Description, ExpectedSize, FormatProvider, FrameBuf,
    MAX_PROBE_HEAD, OutputContract, Region, SampledRegionLimits, Session,
};

use crate::Verdict;
use crate::input::MemorySource;

/// Output one decode may produce: a 1024 × 1024 RGBA frame.
pub(crate) const OUTPUT_BYTES: u64 = 4 << 20;
/// The workspace the host allows one decode, `WORKING_BYTES` in
/// `lt-format-host`'s `book::decode`.
const WORKING_BYTES: u64 = 128 << 20;
/// Bytes a session may read in total, like the host's metered sources.
const READ_BUDGET: u64 = 64 << 20;
/// The longest edge of a scaled decode: the reader's preview edge.
const SCALED_EDGE: u32 = 256;
/// The edge of the corner regions decoded.
const REGION_EDGE: u32 = 64;
/// Samples per axis of a sampled region decode.
const SAMPLES: u32 = 9;
/// Frames of an animation one input decodes, the first included.
pub(crate) const FRAMES: usize = 16;

pub(crate) fn run(provider: &mut dyn FormatProvider, data: &[u8]) -> Verdict {
    run_frames(provider, data, 1)
}

/// [`run`], then the frames after the first, up to `frames` in all. The
/// input is accepted when the first frame decoded and every later frame the
/// host would start did.
pub(crate) fn run_frames(provider: &mut dyn FormatProvider, data: &[u8], frames: usize) -> Verdict {
    let head = &data[..data.len().min(MAX_PROBE_HEAD)];
    let probe = provider.probe(head, None);
    // `probe` is pure: the registry may ask twice and must get one answer.
    assert_eq!(probe, provider.probe(head, None), "probe is not pure");
    if probe.map_or(true, |probe| probe.score == 0) {
        return Verdict::Rejected;
    }
    let _ = provider.supports_large_source(head);
    let Ok(mut session) = provider.open(Box::new(MemorySource::new(data, READ_BUDGET))) else {
        return Verdict::Rejected;
    };
    let Ok(description) = session.describe() else {
        return Verdict::Rejected;
    };
    // A built-in provider's description passes the checks the host applies
    // to worker and Wasm providers.
    assert!(
        description.clone().checked().is_ok(),
        "invalid description {description:?}"
    );
    let mut decoded = decode_targets(session.as_mut(), &description);
    if let Some(limits) = session.sampled_region_limits() {
        decoded |= sample(session.as_mut(), &description, limits);
    }
    let _ = session.pixel_aspect();
    let later = decode_later_frames(session.as_mut(), &description, frames);
    Verdict::of(decoded && later)
}

/// The decodes the reader would ask of this description.
fn targets(description: &Description) -> Vec<DecodeTarget> {
    let (width, height) = (description.width, description.height);
    let mut targets = Vec::new();
    if full_fits(description) {
        targets.push(DecodeTarget::Full);
    }
    if description.modes.scaled {
        targets.push(DecodeTarget::Scaled(SCALED_EDGE));
    }
    if description.modes.region && width > 0 && height > 0 {
        let (w, h) = (width.min(REGION_EDGE), height.min(REGION_EDGE));
        for (x, y) in [(0, 0), (width - w, height - h)] {
            targets.push(DecodeTarget::Region(Region {
                x,
                y,
                width: w,
                height: h,
            }));
        }
    }
    targets
}

/// Whether the description offers a full decode whose native frame fits the
/// output budget.
fn full_fits(description: &Description) -> bool {
    let native = u64::from(description.width)
        .saturating_mul(u64::from(description.height))
        .saturating_mul(u64::from(description.format.bytes_per_pixel()));
    description.modes.full && native <= OUTPUT_BYTES
}

/// Decodes each target the host would start, and says whether one succeeded.
fn decode_targets(session: &mut dyn Session, description: &Description) -> bool {
    let mut decoded = false;
    for target in targets(description) {
        if fits_workspace(session, description, target) {
            decoded |= decode(session, description, 0, target);
        }
    }
    decoded
}

/// Decodes the frames after the first, up to `frames` in all, whole and in
/// order as the player does, and says whether every one the host would start
/// succeeded. A failed frame does not stop the walk: the next one exercises
/// the provider's recovery.
fn decode_later_frames(
    session: &mut dyn Session,
    description: &Description,
    frames: usize,
) -> bool {
    let target = DecodeTarget::Full;
    if !full_fits(description) || !fits_workspace(session, description, target) {
        return true;
    }
    let mut decoded = true;
    for index in 1..description.frames.len().min(frames) {
        let index = u32::try_from(index).expect("FRAMES fits u32");
        decoded &= decode(session, description, index, target);
    }
    decoded
}

/// Whether the host would start this decode: the provider's working set for
/// the target, or else the description's peak, fits the workspace.
fn fits_workspace(session: &dyn Session, description: &Description, target: DecodeTarget) -> bool {
    session
        .working_set(target)
        .unwrap_or(description.peak_working_set)
        <= WORKING_BYTES
}

fn decode(
    session: &mut dyn Session,
    description: &Description,
    index: u32,
    target: DecodeTarget,
) -> bool {
    let Ok(contract) = OutputContract::for_request(description, index, target, OUTPUT_BYTES) else {
        return false;
    };
    let mut sink = FrameBuf::new(contract);
    let result = session.decode(&DecodeRequest { index, target }, &mut sink);
    finish(result.is_ok(), sink)
}

/// The native sampling a lazy tile uses: evenly spaced, nondecreasing
/// coordinates on each axis, into the contract the host builds for it.
fn sample(
    session: &mut dyn Session,
    description: &Description,
    limits: SampledRegionLimits,
) -> bool {
    let (width, height) = (description.width, description.height);
    if width == 0 || height == 0 {
        return false;
    }
    let axis = |extent: u32| -> Vec<u32> {
        (0..SAMPLES)
            .map(|i| {
                let at = u64::from(extent - 1) * u64::from(i) / u64::from(SAMPLES - 1);
                u32::try_from(at).expect("a coordinate inside the extent")
            })
            .collect()
    };
    let (xs, ys) = (axis(width), axis(height));
    if let Some(chunks) = limits.chunks {
        let _ = chunks.fits(&xs, &ys);
    }
    let contract = OutputContract {
        size: ExpectedSize::Exact {
            width: SAMPLES,
            height: SAMPLES,
        },
        format: description.format,
        alpha: description.alpha,
        max_bytes: OUTPUT_BYTES,
    };
    let mut sink = FrameBuf::new(contract);
    let result = session.decode_samples(&xs, &ys, &mut sink);
    finish(result.is_ok(), sink)
}

/// A provider that reports success has committed a frame the contract took.
fn finish(succeeded: bool, sink: FrameBuf) -> bool {
    if !succeeded {
        return false;
    }
    let frame = match sink.finish() {
        Ok(frame) => frame,
        Err(error) => panic!("decode succeeded without a committed frame: {error}"),
    };
    assert_eq!(
        Some(frame.pixels.len() as u64),
        frame.shape.frame_bytes(),
        "a committed frame holds its shape's bytes"
    );
    true
}

#[cfg(test)]
mod tests {
    use lt_format_api::{AlphaMode, DecodeModes, FrameSink, PixelFormat, ProviderError};

    use super::*;

    fn description(width: u32, height: u32, modes: DecodeModes) -> Description {
        Description {
            width,
            height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Opaque,
            frames: Vec::new(),
            plays: lt_format_api::PlayCount::ONCE,
            page_count: 0,
            orientation: 0,
            icc_profile: None,
            color: lt_format_api::ColorInfo::default(),
            modes,
            vector: false,
            peak_working_set: 0,
        }
    }

    #[test]
    fn full_decodes_are_skipped_above_the_budget_and_regions_hug_the_corners() {
        let all = DecodeModes {
            full: true,
            scaled: true,
            region: true,
        };
        let big = targets(&description(4096, 4096, all));
        assert!(!big.contains(&DecodeTarget::Full));
        assert!(big.contains(&DecodeTarget::Scaled(SCALED_EDGE)));
        assert!(big.contains(&DecodeTarget::Region(Region {
            x: 4096 - 64,
            y: 4096 - 64,
            width: 64,
            height: 64
        })));
        assert_eq!(
            targets(&description(0, 5, all)),
            [DecodeTarget::Full, DecodeTarget::Scaled(256)],
            "an empty image gets no corner regions"
        );
        assert_eq!(
            targets(&description(10, 10, all))[0],
            DecodeTarget::Full,
            "small frames decode at native size"
        );
    }

    struct Lazy;

    impl Session for Lazy {
        fn describe(&mut self) -> Result<Description, ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn decode(
            &mut self,
            _: &DecodeRequest,
            _: &mut dyn FrameSink,
        ) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    #[test]
    #[should_panic(expected = "decode succeeded without a committed frame")]
    fn success_without_a_commit_is_a_contract_violation() {
        let description = description(2, 2, DecodeModes::default());
        let contract =
            OutputContract::for_request(&description, 0, DecodeTarget::Full, OUTPUT_BYTES);
        assert!(contract.is_err(), "full decodes are not offered");
        let contract = OutputContract {
            size: ExpectedSize::Exact {
                width: 2,
                height: 2,
            },
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Opaque,
            max_bytes: OUTPUT_BYTES,
        };
        let mut sink = FrameBuf::new(contract);
        let result = Lazy.decode(
            &DecodeRequest {
                index: 0,
                target: DecodeTarget::Full,
            },
            &mut sink,
        );
        assert!(Lazy.describe().is_err());
        finish(result.is_ok(), sink);
    }

    /// A session that may not decode, with an optional working-set estimate.
    struct Bomb(Option<u64>);

    impl Session for Bomb {
        fn describe(&mut self) -> Result<Description, ProviderError> {
            Err(ProviderError::Unsupported)
        }

        fn working_set(&self, _: DecodeTarget) -> Option<u64> {
            self.0
        }

        fn decode(
            &mut self,
            _: &DecodeRequest,
            _: &mut dyn FrameSink,
        ) -> Result<(), ProviderError> {
            panic!("a decode past the workspace started")
        }
    }

    #[test]
    fn a_region_of_a_canvas_past_the_workspace_is_not_decoded() {
        // A HEIF grid's 32768 × 32768 canvas: libheif decodes it whole even
        // for a 64 × 64 corner.
        let regions = DecodeModes {
            region: true,
            ..DecodeModes::default()
        };
        let canvas = Description {
            peak_working_set: 6 << 30,
            ..description(32_768, 32_768, regions)
        };
        assert!(
            targets(&canvas).len() == 2,
            "two corner regions are asked for"
        );
        assert!(!decode_targets(&mut Bomb(None), &canvas));
        assert!(!decode_targets(
            &mut Bomb(Some(WORKING_BYTES + 1)),
            &description(8, 8, regions)
        ));
        let corner = targets(&canvas)[0];
        assert!(fits_workspace(&Bomb(Some(WORKING_BYTES)), &canvas, corner));
        assert!(fits_workspace(
            &Bomb(None),
            &description(8, 8, regions),
            corner
        ));
        assert!(Bomb(None).describe().is_err());
    }

    #[test]
    fn sampled_decodes_need_pixels_and_an_implementation() {
        let limits = SampledRegionLimits {
            workspace: 0,
            chunks: None,
        };
        assert!(!sample(
            &mut Lazy,
            &description(0, 1, DecodeModes::default()),
            limits
        ));
        assert!(!sample(
            &mut Lazy,
            &description(3, 3, DecodeModes::default()),
            limits
        ));
    }

    #[test]
    fn a_damaged_later_frame_fails_only_when_later_frames_are_walked() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../corpus/probe_animated");
        for name in ["apng-second-frame-damaged", "webp-second-frame-damaged"] {
            let bytes = std::fs::read(dir.join(name)).expect("seed present");
            let mut provider = lt_image::AnimatedProvider::default();
            assert_eq!(
                run_frames(&mut provider, &bytes, 1),
                Verdict::Accepted,
                "{name}: frame 0 decodes"
            );
            assert_eq!(
                run_frames(&mut provider, &bytes, 16),
                Verdict::Rejected,
                "{name}: frame 1 fails"
            );
        }
    }
}
