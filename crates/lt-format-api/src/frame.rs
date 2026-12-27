//! Host-owned output and the checks every executor shares.
//!
//! The host derives an [`OutputContract`] from the session's description and
//! the request, then hands the provider a [`FrameBuf`]. Built-in, Wasm and
//! worker providers all write through the same checks, so a bad stride, a
//! wrong size or a missing commit fails identically everywhere.

use crate::document::{PageGeometry, PageView};
use crate::provider::FrameSink;
use crate::types::{
    AlphaMode, DecodeTarget, Description, FrameShape, Limit, PixelFormat, ProviderError, Region,
};

/// The dimensions a decode must produce.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpectedSize {
    /// Exactly these dimensions.
    Exact {
        /// Required width.
        width: u32,
        /// Required height.
        height: u32,
    },
    /// The longest edge at most `max_edge`, never larger than native.
    Within {
        /// Longest permitted edge.
        max_edge: u32,
        /// Native width.
        width: u32,
        /// Native height.
        height: u32,
    },
}

/// What the host accepts from one decode call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputContract {
    /// Required dimensions.
    pub size: ExpectedSize,
    /// Required pixel format, as described.
    pub format: PixelFormat,
    /// Required alpha mode, as described.
    pub alpha: AlphaMode,
    /// Output bytes the host reserved for this call.
    pub max_bytes: u64,
}

impl OutputContract {
    /// Checks `target` and `index` against `description` and derives the
    /// output the provider must produce.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] for a mode the session lacks, and
    /// [`ProviderError::OutputRejected`] for an index or region outside the
    /// source.
    pub fn for_request(
        description: &Description,
        index: u32,
        target: DecodeTarget,
        max_bytes: u64,
    ) -> Result<Self, ProviderError> {
        if !description.modes.supports(&target) {
            return Err(ProviderError::Unsupported);
        }
        check_index(description, index)?;
        let geometry = PageGeometry {
            width: description.width,
            height: description.height,
            max_edge: description.width.max(description.height),
        };
        Self::for_geometry(description, &geometry, target, max_bytes)
    }

    /// Like [`Self::for_request`] for a document page, whose size and
    /// ceiling come from [`PageGeometry`] rather than the description: `Full`
    /// is the page's baseline size, `Scaled` may exceed it up to the ceiling,
    /// and a region lies in baseline coordinates.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] for a mode the session lacks, and
    /// [`ProviderError::OutputRejected`] for an index or region outside the page.
    pub fn for_page(
        description: &Description,
        geometry: &PageGeometry,
        index: u32,
        target: DecodeTarget,
        max_bytes: u64,
    ) -> Result<Self, ProviderError> {
        if !description.modes.supports(&target) {
            return Err(ProviderError::Unsupported);
        }
        check_index(description, index)?;
        Self::for_geometry(description, geometry, target, max_bytes)
    }

    /// The contract for a [`PageView`]: exactly the window, in the scaled
    /// page's coordinates.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] when the session lacks region decode, and
    /// [`ProviderError::OutputRejected`] for an index, edge or window outside
    /// the page.
    pub fn for_view(
        description: &Description,
        geometry: &PageGeometry,
        view: &PageView,
        max_bytes: u64,
    ) -> Result<Self, ProviderError> {
        if !description.modes.region {
            return Err(ProviderError::Unsupported);
        }
        check_index(description, view.index)?;
        if view.edge == 0 || view.edge > geometry.max_edge {
            return Err(ProviderError::OutputRejected(format!(
                "view edge {} outside 1..={}",
                view.edge, geometry.max_edge
            )));
        }
        let (width, height) = geometry.scaled(view.edge);
        check_region(view.window, width, height)?;
        Ok(Self {
            size: ExpectedSize::Exact {
                width: view.window.width,
                height: view.window.height,
            },
            format: description.format,
            alpha: description.alpha,
            max_bytes,
        })
    }

    fn for_geometry(
        description: &Description,
        geometry: &PageGeometry,
        target: DecodeTarget,
        max_bytes: u64,
    ) -> Result<Self, ProviderError> {
        let (width, height) = (geometry.width, geometry.height);
        if width == 0 || height == 0 {
            return Err(ProviderError::OutputRejected(
                "the page has no pixels".into(),
            ));
        }
        let size = match target {
            DecodeTarget::Full => ExpectedSize::Exact { width, height },
            DecodeTarget::Scaled(0) => {
                return Err(ProviderError::OutputRejected("scaled edge of 0".into()));
            }
            DecodeTarget::Scaled(edge) if description.vector => {
                let (width, height) = vector_size(width, height, edge);
                ExpectedSize::Exact { width, height }
            }
            DecodeTarget::Scaled(max_edge) => {
                let (width, height) = geometry.ceiling();
                ExpectedSize::Within {
                    max_edge,
                    width: width.max(geometry.width),
                    height: height.max(geometry.height),
                }
            }
            DecodeTarget::Region(region) => {
                check_region(region, width, height)?;
                ExpectedSize::Exact {
                    width: region.width,
                    height: region.height,
                }
            }
        };
        Ok(Self {
            size,
            format: description.format,
            alpha: description.alpha,
            max_bytes,
        })
    }

    fn check(&self, shape: &FrameShape) -> Result<u64, ProviderError> {
        if shape.format != self.format || shape.alpha != self.alpha {
            return Err(ProviderError::OutputRejected(format!(
                "shape {:?}/{:?} differs from described {:?}/{:?}",
                shape.format, shape.alpha, self.format, self.alpha
            )));
        }
        if shape.width == 0 || shape.height == 0 {
            return Err(ProviderError::OutputRejected(format!(
                "empty frame {}x{}",
                shape.width, shape.height
            )));
        }
        let fits = match self.size {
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
        if !fits {
            return Err(ProviderError::OutputRejected(format!(
                "{}x{} does not satisfy {:?}",
                shape.width, shape.height, self.size
            )));
        }
        let bytes = shape
            .frame_bytes()
            .ok_or_else(|| ProviderError::OutputRejected("frame size overflows u64".into()))?;
        if bytes > self.max_bytes {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        Ok(bytes)
    }
}

fn check_index(description: &Description, index: u32) -> Result<(), ProviderError> {
    let frames = u32::try_from(description.frames.len())
        .map_err(|_| ProviderError::OutputRejected("frame count exceeds u32".into()))?;
    let indices = frames.max(description.page_count).max(1);
    if index >= indices {
        return Err(ProviderError::OutputRejected(format!(
            "index {index} outside {indices} frames or pages"
        )));
    }
    Ok(())
}

/// The size a [`Description::vector`] source
/// renders for `scaled(edge)`: the longest edge is exactly `edge`, and the
/// other keeps the native aspect ratio, rounded to the nearest pixel and at
/// least one.
#[must_use]
pub fn vector_size(width: u32, height: u32, edge: u32) -> (u32, u32) {
    let (long, short) = (width.max(height).max(1), width.min(height));
    let scaled = (u64::from(short) * u64::from(edge) + u64::from(long) / 2) / u64::from(long);
    let scaled = u32::try_from(scaled.max(1)).expect("the short edge scales below the long one");
    if width >= height {
        (edge, scaled)
    } else {
        (scaled, edge)
    }
}

fn check_region(region: Region, width: u32, height: u32) -> Result<(), ProviderError> {
    let inside = region.width >= 1
        && region.height >= 1
        && region
            .x
            .checked_add(region.width)
            .is_some_and(|right| right <= width)
        && region
            .y
            .checked_add(region.height)
            .is_some_and(|bottom| bottom <= height);
    if inside {
        Ok(())
    } else {
        Err(ProviderError::OutputRejected(format!(
            "region {region:?} outside {width}x{height}"
        )))
    }
}

/// A committed frame: tightly packed rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// The validated shape.
    pub shape: FrameShape,
    /// `shape.height` rows of `shape.row_bytes()` bytes.
    pub pixels: Vec<u8>,
}

#[derive(Debug)]
enum State {
    Open,
    Reserved {
        shape: FrameShape,
        output: FrameShape,
        row_bytes: usize,
        sample_rows: Vec<usize>,
        sample_cols: Vec<usize>,
        pixels: Vec<u8>,
        written: Vec<bool>,
        remaining: u32,
    },
    Committed(Frame),
    Rejected(ProviderError),
}

/// What a [`FrameBuf`] keeps of the rows the contract admits.
#[derive(Clone, Copy, Debug)]
enum Keep {
    /// Every row as written.
    Full,
    /// Samples of a smaller size, within the bytes given.
    Preview {
        width: u32,
        height: u32,
        max_bytes: u64,
    },
    /// `Rgba16` rows rounded to `Rgba8`, within the bytes given.
    Narrowed { max_bytes: u64 },
}

/// Host memory a provider writes one frame into.
#[derive(Debug)]
pub struct FrameBuf {
    contract: OutputContract,
    keep: Keep,
    state: State,
}

impl FrameBuf {
    /// An empty buffer that accepts only output matching `contract`.
    #[must_use]
    pub const fn new(contract: OutputContract) -> Self {
        Self {
            contract,
            keep: Keep::Full,
            state: State::Open,
        }
    }

    /// Validates a decoder's full-sized rows but stores a sampled preview.
    /// The pixel centres of the preview select the retained source samples.
    #[must_use]
    pub const fn preview(
        contract: OutputContract,
        width: u32,
        height: u32,
        max_bytes: u64,
    ) -> Self {
        Self {
            contract,
            keep: Keep::Preview {
                width,
                height,
                max_bytes,
            },
            state: State::Open,
        }
    }

    /// Validates a decoder's `Rgba16` rows against `contract` but stores
    /// them rounded to `Rgba8` as they arrive, so the frame never takes
    /// more than its 8-bit size, at most `max_bytes`.
    ///
    /// # Panics
    ///
    /// When `contract` is for a format other than [`PixelFormat::Rgba16`].
    #[must_use]
    pub const fn narrowed(contract: OutputContract, max_bytes: u64) -> Self {
        assert!(
            matches!(contract.format, PixelFormat::Rgba16),
            "only Rgba16 narrows to Rgba8"
        );
        Self {
            contract,
            keep: Keep::Narrowed { max_bytes },
            state: State::Open,
        }
    }

    /// The contract this buffer enforces.
    #[must_use]
    pub const fn contract(&self) -> &OutputContract {
        &self.contract
    }

    /// The committed frame.
    ///
    /// # Errors
    ///
    /// The first rejection, or [`ProviderError::OutputRejected`] when the
    /// provider never committed.
    pub fn finish(self) -> Result<Frame, ProviderError> {
        match self.state {
            State::Committed(frame) => Ok(frame),
            State::Rejected(error) => Err(error),
            State::Open | State::Reserved { .. } => Err(ProviderError::OutputRejected(
                "decode returned without commit".into(),
            )),
        }
    }

    /// Rejection is sticky: once output breaks the contract the frame can
    /// never be committed.
    fn reject(&mut self, error: ProviderError) -> ProviderError {
        self.state = State::Rejected(error.clone());
        error
    }
}

impl FrameSink for FrameBuf {
    fn reserve(&mut self, shape: FrameShape) -> Result<(), ProviderError> {
        match &self.state {
            State::Open => {}
            State::Rejected(error) => return Err(error.clone()),
            State::Reserved { .. } | State::Committed(_) => {
                let error = ProviderError::OutputRejected("reserve called twice".into());
                return Err(self.reject(error));
            }
        }
        let bytes = match self.contract.check(&shape) {
            Ok(bytes) => bytes,
            Err(error) => return Err(self.reject(error)),
        };
        let mut output = shape;
        let max_bytes = match self.keep {
            Keep::Full => None,
            Keep::Preview {
                width,
                height,
                max_bytes,
            } => {
                if width == 0 || height == 0 || width > shape.width || height > shape.height {
                    return Err(
                        self.reject(ProviderError::OutputRejected("invalid preview size".into()))
                    );
                }
                output.width = width;
                output.height = height;
                Some(max_bytes)
            }
            Keep::Narrowed { max_bytes } => {
                output.format = PixelFormat::Rgba8;
                Some(max_bytes)
            }
        };
        let output_bytes = match max_bytes {
            None => bytes,
            Some(max_bytes) => output
                .frame_bytes()
                .filter(|bytes| *bytes <= max_bytes)
                .ok_or_else(|| self.reject(ProviderError::LimitExceeded(Limit::OutputBytes)))?,
        };
        let sampled = (output.width, output.height) != (shape.width, shape.height);
        let row_bytes = shape.row_bytes().and_then(|row| usize::try_from(row).ok());
        let (Some(row_bytes), Ok(len)) = (row_bytes, usize::try_from(output_bytes)) else {
            return Err(self.reject(ProviderError::LimitExceeded(Limit::OutputBytes)));
        };
        // The size is the provider's claim, bounded only by the caller's
        // budget; failing the allocation must fail the call, not the host.
        let mut pixels = Vec::new();
        if pixels.try_reserve_exact(len).is_err() {
            return Err(self.reject(ProviderError::LimitExceeded(Limit::Memory)));
        }
        pixels.resize(len, 0);
        self.state = State::Reserved {
            shape,
            output,
            row_bytes,
            sample_rows: if sampled {
                (0..output.height)
                    .map(|y| sample(y, shape.height, output.height))
                    .collect()
            } else {
                Vec::new()
            },
            sample_cols: if sampled {
                (0..output.width)
                    .map(|x| sample(x, shape.width, output.width))
                    .collect()
            } else {
                Vec::new()
            },
            pixels,
            written: vec![false; shape.height as usize],
            remaining: shape.height,
        };
        Ok(())
    }

    fn write_rows(&mut self, first_row: u32, data: &[u8]) -> Result<(), ProviderError> {
        let State::Reserved {
            shape,
            output,
            row_bytes,
            sample_rows,
            sample_cols,
            pixels,
            written,
            remaining,
        } = &mut self.state
        else {
            let error = match &self.state {
                State::Rejected(error) => return Err(error.clone()),
                _ => ProviderError::OutputRejected("write outside a reservation".into()),
            };
            return Err(self.reject(error));
        };
        if data.is_empty() || !data.len().is_multiple_of(*row_bytes) {
            let error = ProviderError::OutputRejected(format!(
                "{} bytes is not a whole number of {}-byte rows",
                data.len(),
                row_bytes
            ));
            return Err(self.reject(error));
        }
        let rows = data.len() / *row_bytes;
        let first = first_row as usize;
        if first
            .checked_add(rows)
            .is_none_or(|end| end > shape.height as usize)
        {
            let error = ProviderError::OutputRejected(format!(
                "rows {first}..{} outside height {}",
                first + rows,
                shape.height
            ));
            return Err(self.reject(error));
        }
        if !sample_rows.is_empty() {
            let begin = sample_rows.partition_point(|&source| source < first);
            let end = sample_rows.partition_point(|&source| source < first + rows);
            let stride = output.width as usize * output.format.bytes_per_pixel() as usize;
            let channels = output.format.bytes_per_pixel() as usize;
            for (y, &source_y) in sample_rows.iter().enumerate().take(end).skip(begin) {
                let source_row = (source_y - first) * *row_bytes;
                for (x, &source_x) in sample_cols.iter().enumerate() {
                    let source = source_row + source_x * channels;
                    let target = y * stride + x * channels;
                    pixels[target..target + channels]
                        .copy_from_slice(&data[source..source + channels]);
                }
            }
        } else if output.format == shape.format {
            let start = first * *row_bytes;
            pixels[start..start + data.len()].copy_from_slice(data);
        } else {
            // Rgba16 narrowing to Rgba8: one output byte per 16-bit sample.
            let start = first * *row_bytes / 2;
            let narrowed = &mut pixels[start..start + data.len() / 2];
            for (level, sample) in narrowed.iter_mut().zip(data.as_chunks::<2>().0) {
                *level = crate::types::rgba8_sample(u16::from_le_bytes(*sample));
            }
        }
        for flag in &mut written[first..first + rows] {
            if !*flag {
                *flag = true;
                *remaining -= 1;
            }
        }
        Ok(())
    }

    fn commit(&mut self) -> Result<(), ProviderError> {
        match std::mem::replace(&mut self.state, State::Open) {
            State::Reserved {
                output: shape,
                pixels,
                remaining: 0,
                ..
            } => {
                self.state = State::Committed(Frame { shape, pixels });
                Ok(())
            }
            State::Reserved { remaining, .. } => Err(self.reject(ProviderError::OutputRejected(
                format!("commit with {remaining} rows unwritten"),
            ))),
            State::Rejected(error) => {
                self.state = State::Rejected(error.clone());
                Err(error)
            }
            State::Open | State::Committed(_) => Err(self.reject(ProviderError::OutputRejected(
                "commit without a reservation".into(),
            ))),
        }
    }
}

fn sample(index: u32, source: u32, output: u32) -> usize {
    // u128 covers every valid u32 width, including the doubling for centres.
    let coordinate = (2 * u128::from(index) + 1) * u128::from(source) / (2 * u128::from(output));
    usize::try_from(coordinate).expect("sample is within source")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{DecodeModes, PlayCount};

    #[test]
    fn preview_samples_validated_rows_without_allocating_native_pixels() {
        let contract =
            OutputContract::for_request(&description(8, 6), 0, DecodeTarget::Full, 192).unwrap();
        let mut sink = FrameBuf::preview(contract, 3, 2, 24);
        sink.reserve(shape(8, 6)).unwrap();
        for y in (0..6).rev() {
            let row = (0..8)
                .flat_map(|x| [x, u8::try_from(y).unwrap(), 0, 255])
                .collect::<Vec<_>>();
            sink.write_rows(y, &row).unwrap();
        }
        sink.commit().unwrap();
        let frame = sink.finish().unwrap();
        assert_eq!(frame.shape, shape(3, 2));
        assert_eq!(
            frame.pixels,
            [
                1, 1, 0, 255, 4, 1, 0, 255, 6, 1, 0, 255, 1, 4, 0, 255, 4, 4, 0, 255, 6, 4, 0, 255,
            ]
        );
        let mut incomplete = FrameBuf::preview(contract, 3, 2, 24);
        incomplete.reserve(shape(8, 6)).unwrap();
        for row in [1, 4] {
            incomplete.write_rows(row, &[0; 32]).unwrap();
        }
        assert!(incomplete.commit().is_err());
        assert!(
            FrameBuf::preview(contract, 3, 2, 23)
                .reserve(shape(8, 6))
                .is_err()
        );
        assert!(
            FrameBuf::preview(contract, 9, 2, 200)
                .reserve(shape(8, 6))
                .is_err()
        );
    }

    #[test]
    fn narrowed_rgba16_rows_round_to_rgba8_as_they_arrive() {
        let mut deep = description(2, 2);
        deep.format = PixelFormat::Rgba16;
        let contract = OutputContract::for_request(&deep, 0, DecodeTarget::Full, 32).unwrap();
        let mut wide = shape(2, 2);
        wide.format = PixelFormat::Rgba16;
        let samples = |levels: [u16; 8]| -> Vec<u8> {
            levels
                .iter()
                .flat_map(|level| level.to_le_bytes())
                .collect()
        };
        let mut sink = FrameBuf::narrowed(contract, 16);
        sink.reserve(wide).unwrap();
        sink.write_rows(1, &samples([0, 128, 129, 255, 385, 386, 65_534, 65_535]))
            .unwrap();
        sink.write_rows(0, &samples([0x00ff; 8])).unwrap();
        sink.commit().unwrap();
        let frame = sink.finish().unwrap();
        assert_eq!(frame.shape, shape(2, 2));
        assert_eq!(
            frame.pixels,
            [[1; 8], [0, 0, 1, 1, 1, 2, 255, 255]].concat()
        );

        let mut sink = FrameBuf::narrowed(contract, 16);
        sink.reserve(wide).unwrap();
        assert!(rejected(sink.write_rows(0, &[0; 8])).contains("whole number"));
        let mut sink = FrameBuf::narrowed(contract, 16);
        sink.reserve(wide).unwrap();
        sink.write_rows(1, &[0; 16]).unwrap();
        assert!(rejected(sink.commit()).contains("1 rows unwritten"));
        assert!(
            rejected(FrameBuf::narrowed(contract, 16).reserve(shape(2, 2)))
                .contains("differs from described"),
            "the provider still writes the described Rgba16"
        );
        assert_eq!(
            FrameBuf::narrowed(contract, 15).reserve(wide),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes)),
            "the narrowed frame keeps to its own budget"
        );
        let contract = OutputContract::for_request(&deep, 0, DecodeTarget::Full, 31).unwrap();
        assert_eq!(
            FrameBuf::narrowed(contract, 16).reserve(wide),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes)),
            "and the Rgba16 frame to the contract's"
        );
    }

    #[test]
    #[should_panic(expected = "only Rgba16 narrows")]
    fn only_an_rgba16_contract_narrows() {
        let contract =
            OutputContract::for_request(&description(1, 1), 0, DecodeTarget::Full, 4).unwrap();
        let _ = FrameBuf::narrowed(contract, 4);
    }

    #[test]
    fn a_page_without_pixels_has_no_contract() {
        let mut document = description(0, 0);
        document.page_count = 1;
        let page = PageGeometry {
            width: 0,
            height: 0,
            max_edge: 100,
        };
        for target in [DecodeTarget::Full, DecodeTarget::Scaled(50)] {
            assert!(OutputContract::for_page(&document, &page, 0, target, u64::MAX).is_err());
            assert!(OutputContract::for_request(&document, 0, target, u64::MAX).is_err());
        }
    }

    fn description(width: u32, height: u32) -> Description {
        Description {
            width,
            height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
            frames: Vec::new(),
            plays: PlayCount::ONCE,
            page_count: 0,
            orientation: 0,
            icc_profile: None,
            color: crate::types::ColorInfo::default(),
            modes: DecodeModes {
                full: true,
                scaled: true,
                region: true,
            },
            vector: false,
            peak_working_set: 0,
        }
    }

    fn shape(width: u32, height: u32) -> FrameShape {
        FrameShape {
            width,
            height,
            format: PixelFormat::Rgba8,
            alpha: AlphaMode::Straight,
        }
    }

    fn full(width: u32, height: u32) -> FrameBuf {
        let contract = OutputContract::for_request(
            &description(width, height),
            0,
            DecodeTarget::Full,
            u64::MAX,
        )
        .unwrap();
        FrameBuf::new(contract)
    }

    fn rejected(result: Result<(), ProviderError>) -> String {
        match result {
            Err(ProviderError::OutputRejected(message)) => message,
            other => panic!("expected OutputRejected, got {other:?}"),
        }
    }

    #[test]
    fn rows_written_in_any_order_commit_into_a_packed_frame() {
        let mut buf = full(2, 3);
        buf.reserve(shape(2, 3)).unwrap();
        buf.write_rows(2, &[3; 8]).unwrap();
        buf.write_rows(0, &[1; 16]).unwrap();
        buf.write_rows(1, &[2; 8]).unwrap();
        buf.commit().unwrap();
        let frame = buf.finish().unwrap();
        assert_eq!(frame.pixels, [[1; 8], [2; 8], [3; 8]].concat());
        assert_eq!(frame.shape, shape(2, 3));
    }

    #[test]
    fn partial_row_writes_are_rejected_as_a_bad_stride() {
        let mut buf = full(2, 2);
        buf.reserve(shape(2, 2)).unwrap();
        assert!(rejected(buf.write_rows(0, &[0; 12])).contains("whole number"));
        assert!(buf.write_rows(0, &[0; 8]).is_err(), "rejection is sticky");
        assert!(buf.finish().is_err());
    }

    #[test]
    fn rows_past_the_reservation_are_rejected() {
        let mut buf = full(2, 2);
        buf.reserve(shape(2, 2)).unwrap();
        assert!(rejected(buf.write_rows(1, &[0; 16])).contains("outside height"));
        let mut buf = full(2, 2);
        buf.reserve(shape(2, 2)).unwrap();
        assert!(rejected(buf.write_rows(u32::MAX, &[0; 8])).contains("outside height"));
    }

    #[test]
    fn dimensions_other_than_requested_are_rejected() {
        let mut buf = full(4, 4);
        assert!(rejected(buf.reserve(shape(4, 5))).contains("does not satisfy"));
    }

    #[test]
    fn format_other_than_described_is_rejected() {
        let mut buf = full(4, 4);
        let mut wrong = shape(4, 4);
        wrong.format = PixelFormat::Bgra8;
        assert!(rejected(buf.reserve(wrong)).contains("differs from described"));
    }

    #[test]
    fn output_above_the_budget_is_a_limit_error() {
        let contract =
            OutputContract::for_request(&description(4, 4), 0, DecodeTarget::Full, 63).unwrap();
        let mut buf = FrameBuf::new(contract);
        assert_eq!(
            buf.reserve(shape(4, 4)),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
    }

    #[test]
    fn an_unallocatable_reservation_fails_the_call() {
        let mut buf = full(u32::MAX, 1 << 22);
        assert_eq!(
            buf.reserve(shape(u32::MAX, 1 << 22)),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        );
    }

    #[test]
    fn decode_without_commit_is_an_error_not_a_blank_page() {
        let mut buf = full(1, 1);
        buf.reserve(shape(1, 1)).unwrap();
        buf.write_rows(0, &[0; 4]).unwrap();
        assert!(rejected(buf.finish().map(drop)).contains("without commit"));
        assert!(rejected(full(1, 1).finish().map(drop)).contains("without commit"));
    }

    #[test]
    fn commit_with_missing_rows_is_rejected() {
        let mut buf = full(1, 2);
        buf.reserve(shape(1, 2)).unwrap();
        buf.write_rows(1, &[0; 4]).unwrap();
        assert!(rejected(buf.commit()).contains("1 rows unwritten"));
    }

    #[test]
    fn calls_out_of_order_are_rejected() {
        let mut buf = full(1, 1);
        assert!(rejected(buf.write_rows(0, &[0; 4])).contains("outside a reservation"));
        let mut buf = full(1, 1);
        assert!(rejected(buf.commit()).contains("without a reservation"));
        let mut buf = full(1, 1);
        buf.reserve(shape(1, 1)).unwrap();
        assert!(rejected(buf.reserve(shape(1, 1))).contains("twice"));
        assert!(
            rejected(buf.commit()).contains("twice"),
            "commit repeats the sticky error"
        );
        let mut buf = full(1, 1);
        buf.reserve(shape(1, 1)).unwrap();
        buf.write_rows(0, &[0; 4]).unwrap();
        buf.commit().unwrap();
        assert!(rejected(buf.commit()).contains("without a reservation"));
        assert!(rejected(buf.reserve(shape(1, 1))).contains("without a reservation"));
    }

    #[test]
    fn scaled_output_fits_the_edge_without_upscaling() {
        let contract = OutputContract::for_request(
            &description(100, 50),
            0,
            DecodeTarget::Scaled(40),
            u64::MAX,
        )
        .unwrap();
        assert!(FrameBuf::new(contract).reserve(shape(40, 20)).is_ok());
        assert!(FrameBuf::new(contract).reserve(shape(41, 20)).is_err());
        assert!(rejected(FrameBuf::new(contract).reserve(shape(0, 20))).contains("empty frame"));
        let contract =
            OutputContract::for_request(&description(10, 5), 0, DecodeTarget::Scaled(40), u64::MAX)
                .unwrap();
        assert!(
            FrameBuf::new(contract).reserve(shape(20, 10)).is_err(),
            "never above native"
        );
        assert!(
            rejected(
                OutputContract::for_request(&description(10, 5), 0, DecodeTarget::Scaled(0), 1)
                    .map(drop)
            )
            .contains("edge of 0")
        );
    }

    #[test]
    fn vector_sources_render_exactly_the_requested_edge_above_native_too() {
        let mut vector = description(100, 50);
        vector.vector = true;
        let reserve = |edge, width, height| {
            let contract =
                OutputContract::for_request(&vector, 0, DecodeTarget::Scaled(edge), 1 << 20)
                    .unwrap();
            FrameBuf::new(contract).reserve(shape(width, height))
        };
        assert!(reserve(400, 400, 200).is_ok(), "four times native");
        assert!(reserve(40, 40, 20).is_ok());
        assert!(reserve(400, 399, 200).is_err(), "never short of the edge");
        assert!(reserve(40, 40, 19).is_err(), "never off the aspect ratio");
        assert_eq!(
            reserve(1000, 1000, 500),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        );
        assert_eq!(vector_size(50, 100, 400), (200, 400));
        assert_eq!(vector_size(3, 1, 2), (2, 1), "rounds to the nearest pixel");
        assert_eq!(
            vector_size(1000, 1, 10),
            (10, 1),
            "keeps at least one pixel"
        );
        assert_eq!(vector_size(7, 7, u32::MAX), (u32::MAX, u32::MAX));
    }

    #[test]
    fn requests_outside_the_source_are_rejected_before_decode() {
        let source = description(10, 10);
        let region = |x, y, width, height| {
            DecodeTarget::Region(Region {
                x,
                y,
                width,
                height,
            })
        };
        assert!(OutputContract::for_request(&source, 0, region(5, 5, 5, 5), 1).is_ok());
        for target in [
            region(6, 5, 5, 5),
            region(0, 0, 0, 1),
            region(u32::MAX, 0, 2, 1),
        ] {
            assert!(
                rejected(OutputContract::for_request(&source, 0, target, 1).map(drop))
                    .contains("outside")
            );
        }
        assert!(
            rejected(OutputContract::for_request(&source, 1, DecodeTarget::Full, 1).map(drop))
                .contains("index 1")
        );
        let mut still = source;
        still.modes.region = false;
        assert_eq!(
            OutputContract::for_request(&still, 0, region(0, 0, 1, 1), 1),
            Err(ProviderError::Unsupported)
        );
    }

    #[test]
    fn pages_and_frames_both_bound_the_index() {
        let mut document = description(1, 1);
        document.page_count = 3;
        assert!(OutputContract::for_request(&document, 2, DecodeTarget::Full, 1).is_ok());
        assert!(OutputContract::for_request(&document, 3, DecodeTarget::Full, 1).is_err());
    }
    #[test]
    fn document_pages_render_to_their_own_baseline_and_up_to_their_ceiling() {
        let mut document = description(10, 10);
        document.page_count = 2;
        let page = PageGeometry {
            width: 300,
            height: 400,
            max_edge: 1600,
        };
        let size = |target| {
            OutputContract::for_page(&document, &page, 1, target, u64::MAX)
                .unwrap()
                .size
        };
        assert_eq!(
            size(DecodeTarget::Full),
            ExpectedSize::Exact {
                width: 300,
                height: 400
            }
        );
        assert_eq!(
            size(DecodeTarget::Scaled(900)),
            ExpectedSize::Within {
                max_edge: 900,
                width: 1200,
                height: 1600
            }
        );
        assert_eq!(
            size(DecodeTarget::Region(Region {
                x: 100,
                y: 0,
                width: 200,
                height: 400
            })),
            ExpectedSize::Exact {
                width: 200,
                height: 400
            }
        );
        let beyond = DecodeTarget::Region(Region {
            x: 101,
            y: 0,
            width: 200,
            height: 1,
        });
        assert!(OutputContract::for_page(&document, &page, 1, beyond, 1).is_err());
        assert!(OutputContract::for_page(&document, &page, 2, DecodeTarget::Full, 1).is_err());
        let mut frame = FrameBuf::new(
            OutputContract::for_page(&document, &page, 0, DecodeTarget::Scaled(900), u64::MAX)
                .unwrap(),
        );
        assert!(frame.reserve(shape(675, 900)).is_ok());
    }

    #[test]
    fn views_must_name_a_reachable_window_of_the_scaled_page() {
        let mut document = description(10, 10);
        document.page_count = 1;
        let page = PageGeometry {
            width: 300,
            height: 400,
            max_edge: 1600,
        };
        let view = |edge, x, width| PageView {
            index: 0,
            edge,
            window: Region {
                x,
                y: 0,
                width,
                height: 10,
            },
        };
        let contract = |view| OutputContract::for_view(&document, &page, &view, u64::MAX);
        assert_eq!(
            contract(view(1600, 1200, 0)).map(|c| c.size).ok(),
            None,
            "an empty window is refused"
        );
        assert_eq!(
            contract(view(1600, 1000, 200)).unwrap().size,
            ExpectedSize::Exact {
                width: 200,
                height: 10
            }
        );
        assert!(
            contract(view(1600, 1001, 200)).is_err(),
            "past the right edge"
        );
        assert!(
            contract(view(1601, 0, 1)).is_err(),
            "beyond the DPI ceiling"
        );
        assert!(contract(view(0, 0, 1)).is_err());
        document.modes.region = false;
        assert_eq!(
            OutputContract::for_view(&document, &page, &view(10, 0, 1), 1),
            Err(ProviderError::Unsupported)
        );
    }
}
