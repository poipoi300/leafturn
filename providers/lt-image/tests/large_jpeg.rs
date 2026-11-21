//! Generated inputs under MIT OR Apache-2.0.

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;

use std::sync::atomic::Ordering;

use allocation::{LIVE, PEAK};
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider, FrameBuf, OutputContract, ReadError,
};
use lt_image::ImageProvider;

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

#[test]
fn large_jpeg_metadata_and_progressive_coefficients_fit_their_credits() {
    use oxiarc_jpeg::{
        EncodeOptions, EncodeProcess, InputColor, encode_to_vec, encode_to_vec_with_options,
    };

    let jpeg = encode_to_vec(&[110; 256], 16, 16, InputColor::Luma, 90).unwrap();
    let mut encoded = jpeg[..2].to_vec();
    for _ in 0..20_000 {
        // JPEG COM with an empty payload.
        encoded.extend([0xff, 0xfe, 0, 2]);
    }
    encoded.extend(&jpeg[2..]);
    let input = ImageProvider::metadata_credit(&encoded[..16], encoded.len() as u64)
        + encoded.len().next_power_of_two() as u64;
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let mut provider = ImageProvider::reader();
    let mut metadata_heavy = provider.open(Box::new(Memory(encoded))).unwrap();
    assert!(!metadata_heavy.describe().unwrap().modes.scaled);
    assert!((PEAK.load(Ordering::Relaxed) - baseline) as u64 <= input);

    let (width, height) = (4096_u16, 3072_u16);
    let encoded = encode_to_vec_with_options(
        &vec![110; usize::from(width) * usize::from(height)],
        width,
        height,
        InputColor::Luma,
        &EncodeOptions {
            process: EncodeProcess::Progressive,
            ..EncodeOptions::default()
        },
    )
    .unwrap();
    let mut progressive = provider.open(Box::new(Memory(encoded))).unwrap();
    let description = progressive.describe().unwrap();
    assert!(description.modes.scaled);
    let target = DecodeTarget::Scaled(1024);
    let workspace = progressive.working_set(target).unwrap();
    assert!(workspace > 48 << 20 && workspace < 64 << 20);
    let mut sink =
        FrameBuf::new(OutputContract::for_request(&description, 0, target, 4 << 20).unwrap());
    progressive
        .decode(&DecodeRequest { index: 0, target }, &mut sink)
        .unwrap();
    let frame = sink.finish().unwrap();
    assert_eq!((frame.shape.width, frame.shape.height), (1024, 768));
    assert_eq!(&frame.pixels[..4], &[110, 110, 110, 255]);
}
