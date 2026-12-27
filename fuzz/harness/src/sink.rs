//! A plugin's `reserve`, `write-rows` and `commit` calls against the host's
//! output contract.
//!
//! The input picks a description, a request and a budget, which the host
//! turns into an [`OutputContract`], and then a sequence of sink calls such
//! as a buggy or hostile provider might make. A small model of the contract
//! predicts which calls the [`FrameBuf`] admits; the two must agree call for
//! call, and a committed frame must hold exactly the rows the model saw
//! written, sampled when the buffer keeps a preview and rounded to 8 bits
//! when it narrows `Rgba16`.

use lt_format_api::{
    AlphaMode, Blend, DecodeModes, DecodeTarget, Description, Disposal, ExpectedSize, FrameBuf,
    FrameShape, FrameSink, FrameTiming, OutputContract, PixelFormat, Region, vector_size,
};

use crate::Verdict;
use crate::input::Input;

/// The largest output budget drawn, so the model's copy stays cheap.
const BUDGET: u64 = 1 << 20;
/// Sink calls per input.
const CALLS: usize = 64;
/// Rows one write may carry.
const ROWS: u32 = 4;

const FORMATS: [PixelFormat; 4] = [
    PixelFormat::Rgba8,
    PixelFormat::Bgra8,
    PixelFormat::Gray8,
    PixelFormat::Rgba16,
];
const ALPHAS: [AlphaMode; 3] = [
    AlphaMode::Opaque,
    AlphaMode::Straight,
    AlphaMode::Premultiplied,
];

/// A dimension: usually small, sometimes anything a `u32` holds.
fn dimension(input: &mut Input<'_>) -> u32 {
    let raw = input.u32();
    if raw & 0x8000_0000 == 0 {
        raw % 300
    } else {
        raw.rotate_left(7)
    }
}

fn description(input: &mut Input<'_>) -> Description {
    let modes = input.u8();
    Description {
        width: dimension(input),
        height: dimension(input),
        format: FORMATS[usize::from(input.u8() % 4)],
        alpha: ALPHAS[usize::from(input.u8() % 3)],
        frames: vec![
            FrameTiming {
                delay_ms: 100,
                disposal: Disposal::None,
                blend: Blend::Over,
            };
            usize::from(input.u8() % 4)
        ],
        plays: lt_format_api::PlayCount::ONCE,
        page_count: u32::from(input.u8() % 4),
        orientation: input.u8() % 10,
        icc_profile: None,
        color: lt_format_api::ColorInfo::default(),
        modes: DecodeModes {
            full: modes & 1 != 0,
            scaled: modes & 2 != 0,
            region: modes & 4 != 0,
        },
        // A spare mode bit, so existing seeds keep their meaning.
        vector: modes & 8 != 0,
        peak_working_set: 0,
    }
}

fn target(input: &mut Input<'_>) -> DecodeTarget {
    match input.u8() % 3 {
        0 => DecodeTarget::Full,
        1 => DecodeTarget::Scaled(dimension(input)),
        _ => DecodeTarget::Region(Region {
            x: dimension(input),
            y: dimension(input),
            width: dimension(input),
            height: dimension(input),
        }),
    }
}

pub(crate) fn run(data: &[u8]) -> Verdict {
    let mut input = Input::new(data);
    let description = description(&mut input);
    let index = u32::from(input.u8() % 5);
    let target = target(&mut input);
    let max_bytes = u64::from(input.u32()) % (BUDGET + 1);
    let Ok(contract) = OutputContract::for_request(&description, index, target, max_bytes) else {
        return Verdict::Rejected;
    };
    check_contract(&contract, &description, target);
    // Bit 0 keeps a preview, as it always has; bit 1 narrows an `Rgba16`
    // contract instead.
    let mode = input.u8();
    let keep = if mode & 1 == 1 {
        let (width, height) = (dimension(&mut input), dimension(&mut input));
        Keep::Preview(width, height, u64::from(input.u32()) % (BUDGET + 1))
    } else if mode & 2 == 2 && contract.format == PixelFormat::Rgba16 {
        Keep::Narrowed(u64::from(input.u32()) % (BUDGET + 1))
    } else {
        Keep::Full
    };
    let mut sink = match keep {
        Keep::Full => FrameBuf::new(contract),
        Keep::Preview(width, height, bytes) => FrameBuf::preview(contract, width, height, bytes),
        Keep::Narrowed(bytes) => FrameBuf::narrowed(contract, bytes),
    };
    let mut model = Model {
        contract,
        keep,
        state: State::Open,
    };
    for call in 0..CALLS {
        if input.is_empty() {
            break;
        }
        match input.u8() % 3 {
            0 => {
                let shape = model.shape(&mut input);
                let admitted = sink.reserve(shape).is_ok();
                model.reserve(shape, admitted);
            }
            1 => {
                let (first_row, pixels) = model.rows(&mut input, call);
                let admitted = sink.write_rows(first_row, &pixels).is_ok();
                model.write(first_row, &pixels, admitted);
            }
            _ => {
                let admitted = sink.commit().is_ok();
                model.commit(admitted);
            }
        }
    }
    model.finish(sink)
}

/// The contract repeats the description and fits the request.
fn check_contract(contract: &OutputContract, description: &Description, target: DecodeTarget) {
    assert_eq!(
        (contract.format, contract.alpha),
        (description.format, description.alpha)
    );
    let (width, height) = (description.width, description.height);
    let expected = match target {
        DecodeTarget::Full => ExpectedSize::Exact { width, height },
        DecodeTarget::Scaled(edge) if description.vector => {
            assert!(edge > 0, "a zero edge was admitted");
            let (width, height) = vector_size(width, height, edge);
            ExpectedSize::Exact { width, height }
        }
        DecodeTarget::Scaled(max_edge) => {
            assert!(max_edge > 0, "a zero edge was admitted");
            ExpectedSize::Within {
                max_edge,
                width,
                height,
            }
        }
        DecodeTarget::Region(region) => {
            assert!(region.width > 0 && region.height > 0);
            assert!(u64::from(region.x) + u64::from(region.width) <= u64::from(width));
            assert!(u64::from(region.y) + u64::from(region.height) <= u64::from(height));
            ExpectedSize::Exact {
                width: region.width,
                height: region.height,
            }
        }
    };
    assert_eq!(contract.size, expected);
}

enum State {
    Open,
    Reserved {
        shape: FrameShape,
        output: FrameShape,
        /// Tightly packed rows as last written.
        pixels: Vec<u8>,
        written: Vec<bool>,
    },
    Committed {
        output: FrameShape,
        pixels: Vec<u8>,
    },
    Rejected,
}

/// What the buffer keeps of admitted rows.
#[derive(Clone, Copy)]
enum Keep {
    Full,
    /// Width, height and byte budget of the sampled preview.
    Preview(u32, u32, u64),
    /// Byte budget of the `Rgba8` frame.
    Narrowed(u64),
}

/// What the contract admits, written out independently of [`FrameBuf`].
struct Model {
    contract: OutputContract,
    keep: Keep,
    state: State,
}

impl Model {
    /// A shape near what the contract wants, sometimes off in one field.
    fn shape(&self, input: &mut Input<'_>) -> FrameShape {
        let (width, height) = match self.contract.size {
            ExpectedSize::Exact { width, height } => (width, height),
            ExpectedSize::Within {
                max_edge,
                width,
                height,
            } => {
                let edge = max_edge.min(width.max(height)).max(1);
                (width.min(edge), height.min(edge))
            }
        };
        let mut shape = FrameShape {
            width,
            height,
            format: self.contract.format,
            alpha: self.contract.alpha,
        };
        match input.u8() % 6 {
            0 => shape.width = dimension(input),
            1 => shape.height = dimension(input),
            2 => shape.format = FORMATS[usize::from(input.u8() % 4)],
            3 => shape.alpha = ALPHAS[usize::from(input.u8() % 3)],
            _ => {}
        }
        shape
    }

    /// Whole rows of the reserved shape, or a deliberately ragged write.
    fn rows(&self, input: &mut Input<'_>, call: usize) -> (u32, Vec<u8>) {
        let row_bytes = match &self.state {
            State::Reserved { shape, .. } => {
                usize::try_from(shape.row_bytes().expect("a reserved shape fit the budget"))
                    .expect("a reserved row fits in memory")
            }
            _ => 4,
        };
        let first_row = match input.u8() % 4 {
            0 => input.u32(),
            _ => u32::from(input.u8()),
        };
        let rows = 1 + u32::from(input.u8()) % ROWS;
        let mut len = row_bytes.saturating_mul(rows as usize).min(1 << 20);
        if input.u8().is_multiple_of(8) {
            len = len
                .saturating_add(usize::from(input.u8()))
                .saturating_sub(128);
        }
        let fill = u8::try_from(call % 251).expect("below 251");
        let pixels = (0..len)
            .map(|i| fill.wrapping_add(u8::try_from(i % 256).expect("below 256")))
            .collect();
        (first_row, pixels)
    }

    fn reject(&mut self, admitted: bool) {
        assert!(!admitted, "the sink admitted a call the contract forbids");
        self.state = State::Rejected;
    }

    fn reserve(&mut self, shape: FrameShape, admitted: bool) {
        if !matches!(self.state, State::Open) {
            return self.reject(admitted);
        }
        match self.admit(shape) {
            Some(output) => {
                assert!(
                    admitted,
                    "the sink refused {shape:?} under {:?}",
                    self.contract
                );
                let bytes = shape.frame_bytes().expect("an admitted shape");
                self.state = State::Reserved {
                    shape,
                    output,
                    pixels: vec![0; usize::try_from(bytes).expect("within the budget")],
                    written: vec![false; shape.height as usize],
                };
            }
            None => self.reject(admitted),
        }
    }

    /// The output a reservation of `shape` would hold, if the contract takes it.
    fn admit(&self, shape: FrameShape) -> Option<FrameShape> {
        let contract = &self.contract;
        let fits = match contract.size {
            ExpectedSize::Exact { width, height } => shape.width == width && shape.height == height,
            ExpectedSize::Within {
                max_edge,
                width,
                height,
            } => {
                shape.width <= width
                    && shape.height <= height
                    && shape.width.max(shape.height) <= max_edge
            }
        };
        let bytes = shape.frame_bytes()?;
        let valid = shape.format == contract.format
            && shape.alpha == contract.alpha
            && shape.width > 0
            && shape.height > 0
            && fits
            && bytes <= contract.max_bytes;
        if !valid {
            return None;
        }
        match self.keep {
            Keep::Full => Some(shape),
            Keep::Preview(width, height, max_bytes) => {
                let output = FrameShape {
                    width,
                    height,
                    ..shape
                };
                (width > 0
                    && height > 0
                    && width <= shape.width
                    && height <= shape.height
                    && output.frame_bytes()? <= max_bytes)
                    .then_some(output)
            }
            Keep::Narrowed(max_bytes) => {
                let output = FrameShape {
                    format: PixelFormat::Rgba8,
                    ..shape
                };
                (output.frame_bytes()? <= max_bytes).then_some(output)
            }
        }
    }

    fn write(&mut self, first_row: u32, data: &[u8], admitted: bool) {
        let State::Reserved {
            shape,
            pixels,
            written,
            ..
        } = &mut self.state
        else {
            return self.reject(admitted);
        };
        let row_bytes =
            usize::try_from(shape.row_bytes().expect("an admitted shape")).expect("fits");
        let first = first_row as usize;
        let count = data.len() / row_bytes;
        let whole = !data.is_empty() && data.len().is_multiple_of(row_bytes);
        if !whole
            || first
                .checked_add(count)
                .is_none_or(|end| end > written.len())
        {
            return self.reject(admitted);
        }
        assert!(
            admitted,
            "the sink refused rows {first}..{} of {}",
            first + count,
            written.len()
        );
        pixels[first * row_bytes..first * row_bytes + data.len()].copy_from_slice(data);
        written[first..first + count].fill(true);
    }

    fn commit(&mut self, admitted: bool) {
        let State::Reserved {
            shape,
            output,
            pixels,
            written,
        } = &self.state
        else {
            return self.reject(admitted);
        };
        if written.contains(&false) {
            return self.reject(admitted);
        }
        assert!(admitted, "the sink refused a commit with every row written");
        let channels = shape.format.bytes_per_pixel() as usize;
        let row_bytes = shape.width as usize * channels;
        let sample = |index: u32, source: u32, output: u32| {
            let coordinate =
                (2 * u128::from(index) + 1) * u128::from(source) / (2 * u128::from(output));
            usize::try_from(coordinate).expect("inside the source")
        };
        let mut sampled = Vec::new();
        for y in 0..output.height {
            let row = &pixels[sample(y, shape.height, output.height) * row_bytes..][..row_bytes];
            for x in 0..output.width {
                let at = sample(x, shape.width, output.width) * channels;
                sampled.extend_from_slice(&row[at..at + channels]);
            }
        }
        if output.format != shape.format {
            // Each little-endian 16-bit sample to the nearest of 255 levels.
            sampled = sampled
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    let level = (u32::from(u16::from_le_bytes(*pair)) * 255 + 65_535 / 2) / 65_535;
                    u8::try_from(level).expect("at most 255")
                })
                .collect();
        }
        self.state = State::Committed {
            output: *output,
            pixels: sampled,
        };
    }

    fn finish(self, sink: FrameBuf) -> Verdict {
        match (self.state, sink.finish()) {
            (State::Committed { output, pixels }, Ok(frame)) => {
                assert_eq!(frame.shape, output);
                assert!(
                    frame.pixels == pixels,
                    "the committed frame differs from the rows written"
                );
                Verdict::Accepted
            }
            (State::Committed { .. }, Err(error)) => panic!("a committed frame was lost: {error}"),
            (_, Ok(frame)) => panic!("an uncommitted frame was returned: {:?}", frame.shape),
            (_, Err(_)) => Verdict::Rejected,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    #[test]
    fn a_full_decode_written_in_two_calls_commits() {
        // 2 × 2 RGBA, opaque, full mode, a full request and a 1 KiB budget;
        // then reserve, write row 0, write row 1 and commit.
        let data = bytes(&[
            &[1],
            &2u32.to_le_bytes(),
            &2u32.to_le_bytes(),
            &[0, 0, 0, 0, 0, 0, 0],
            &1024u32.to_le_bytes(),
            &[0],
            &[0, 5],
            &[1, 1, 0, 0, 1],
            &[1, 1, 1, 0, 1],
            &[2],
        ]);
        assert_eq!(run(&data), Verdict::Accepted);
    }

    #[test]
    fn a_scaled_vector_frame_commits_at_the_requested_edge() {
        // A 3 × 4 vector page scales to 5 × 6 with a requested edge of 6.
        let data = bytes(&[
            &[0b1010],
            &3u32.to_le_bytes(),
            &4u32.to_le_bytes(),
            &[0, 0, 0, 0, 0, 0, 1],
            &6u32.to_le_bytes(),
            &1024u32.to_le_bytes(),
            &[0],
            &[0, 5],
            &[1, 1, 0, 2, 1],
            &[1, 1, 3, 2, 1],
            &[2],
        ]);
        assert_eq!(run(&data), Verdict::Accepted);
    }

    #[test]
    fn a_narrowed_rgba16_decode_commits_rounded_to_8_bits() {
        // 2 × 2 Rgba16, opaque, full mode, a full request and a 1 KiB
        // budget, narrowed within 16 bytes; then reserve, write both rows
        // in one call and commit.
        let data = |narrowed: u32| {
            bytes(&[
                &[1],
                &2u32.to_le_bytes(),
                &2u32.to_le_bytes(),
                &[3, 0, 0, 0, 0, 0, 0],
                &1024u32.to_le_bytes(),
                &[2],
                &narrowed.to_le_bytes(),
                &[0, 5],
                &[1, 1, 0, 1, 1],
                &[2],
            ])
        };
        assert_eq!(run(&data(16)), Verdict::Accepted);
        // A 15-byte budget refuses the 16-byte frame.
        assert_eq!(run(&data(15)), Verdict::Rejected);
    }

    #[test]
    fn requests_the_description_cannot_serve_are_refused_before_any_call() {
        assert_eq!(run(&[0; 32]), Verdict::Rejected);
    }
}
