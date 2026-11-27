//! A long APNG decodes to its last frame. The png crate takes each frame's
//! output line from its byte limit and never gives it back, so a canvas
//! 16,384 pixels wide, whose line is 64 KiB, used up the 48 MiB the
//! provider allowed after 768 frames, and every later decode failed with
//! `LimitExceeded`.

use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider as _, FrameBuf, OutputContract,
    ReadError,
};
use lt_image::AnimatedProvider;
use png::{BitDepth, ColorType, Encoder};

const WIDTH: u32 = 16_384;
const FRAMES: u32 = 1_000;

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

/// The colour of frame `index`: every frame covers the canvas.
fn colour(index: u32) -> [u8; 4] {
    let [low, high, ..] = index.to_le_bytes();
    [low, high, 7, 255]
}

#[test]
fn a_long_wide_apng_decodes_to_its_last_frame() {
    let mut file = Vec::new();
    let mut encoder = Encoder::new(&mut file, WIDTH, 1);
    encoder.set_color(ColorType::Rgba);
    encoder.set_depth(BitDepth::Eight);
    encoder.set_animated(FRAMES, 0).unwrap();
    let mut writer = encoder.write_header().unwrap();
    for index in 0..FRAMES {
        writer.set_frame_delay(1, 10).unwrap();
        writer
            .write_image_data(&colour(index).repeat(WIDTH as usize))
            .unwrap();
    }
    writer.finish().unwrap();

    let mut session = AnimatedProvider::default()
        .open(Box::new(Memory(file)))
        .unwrap();
    let description = session.describe().unwrap();
    assert_eq!(description.frames.len(), FRAMES as usize);
    for index in [FRAMES / 2, FRAMES - 1, 3] {
        let contract =
            OutputContract::for_request(&description, index, DecodeTarget::Full, u64::MAX).unwrap();
        let mut sink = FrameBuf::new(contract);
        let request = DecodeRequest {
            index,
            target: DecodeTarget::Full,
        };
        session.decode(&request, &mut sink).unwrap();
        let pixels = sink.finish().unwrap().pixels;
        assert_eq!(pixels[..4], colour(index), "frame {index}");
    }
}
