//! Generated inputs under MIT OR Apache-2.0.

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;

use std::sync::atomic::Ordering;

use allocation::{LIVE, PEAK};
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider, FrameBuf, OutputContract, ReadError,
};
use lt_image::ImageProvider;
use oxiarc_jpeg::{
    EncodeOptions, EncodeProcess, InputColor, Subsampling, encode_to_vec_with_options,
};

struct Memory(Vec<u8>);

impl ByteSource for Memory {
    fn len(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.0.len());
        let len = bytes.len().min(self.0.len() - start);
        bytes[..len].copy_from_slice(&self.0[start..start + len]);
        Ok(len)
    }
}

/// One test per binary: the metered allocator's peak is process-wide.
#[test]
fn full_comic_page_decodes_within_its_declared_workspace() {
    // A 6.08 MP manga page, the size the low-memory benchmark refused.
    let (width, height) = (1988_u16, 3056_u16);
    let rgb: Vec<u8> = (0..usize::from(width) * usize::from(height) * 3)
        .map(|i| u8::try_from(i * 7919 % 251).unwrap())
        .collect();
    let luma: Vec<u8> = rgb.iter().step_by(3).copied().collect();
    let output = u64::from(width) * u64::from(height) * 4;
    // Decoded samples, the decoder's row buffers and the RGBA strip.
    let rows = 1024 * (u64::from(width) + 31) + (256 << 10);
    let sequential = u64::from(width) * u64::from(height) * 3 + rows;
    let cases = [
        (
            InputColor::Rgb,
            Subsampling::S420,
            EncodeProcess::Sequential,
            sequential,
        ),
        // 125 by 191 MCUs of six blocks, 64 i16 coefficients each.
        (
            InputColor::Rgb,
            Subsampling::S420,
            EncodeProcess::Progressive,
            sequential + 125 * 191 * 6 * 128,
        ),
        (
            InputColor::Luma,
            Subsampling::S444,
            EncodeProcess::Sequential,
            sequential - output / 2,
        ),
    ];
    for (color, subsampling, process, workspace) in cases {
        let pixels = if color == InputColor::Luma {
            &luma
        } else {
            &rgb
        };
        let options = EncodeOptions {
            process,
            subsampling,
            ..EncodeOptions::default()
        };
        let encoded = encode_to_vec_with_options(pixels, width, height, color, &options).unwrap();
        let expected = image::load_from_memory(&encoded).unwrap().into_rgba8();
        let buffered = 2 * encoded.len() as u64;
        let mut session = ImageProvider::reader()
            .open(Box::new(Memory(encoded)))
            .unwrap();
        let description = session.describe().unwrap();
        assert!(description.modes.full);
        let target = DecodeTarget::Full;
        assert_eq!(session.working_set(target), Some(workspace));
        let contract = OutputContract::for_request(&description, 0, target, 64 << 20).unwrap();
        let mut sink = FrameBuf::new(contract);

        let baseline = LIVE.load(Ordering::Relaxed);
        PEAK.store(baseline, Ordering::Relaxed);
        session
            .decode(&DecodeRequest { index: 0, target }, &mut sink)
            .unwrap();
        // The decoder buffers its own copy of the encoded input, which the
        // input credit funds, so only the rest is workspace.
        let peak = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
        assert!(
            peak <= output + workspace + buffered,
            "{color:?} {subsampling:?} {process:?}: peak {peak} over {}",
            output + workspace + buffered,
        );
        let frame = sink.finish().unwrap();
        assert_eq!(frame.pixels, expected.into_raw());
    }
}
