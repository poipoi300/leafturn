//! Decoded frames to the pictures the host shows: square pixels, the display
//! matrix applied, fitted into a box, in the colour host and worker agreed.
//!
//! The common case, upright SDR, converts straight into the destination with
//! one libswscale call. A turned picture is converted into scratch memory
//! and turned into place; an HDR or wide-gamut one is converted to 16-bit
//! RGB and mapped to sRGB by [`ColourMap`]. A stream's pictures are scaled
//! and mapped on several threads, a single picture on the calling thread.

use ffmpeg_next::ffi::{AVColorRange, AVFrame};
use lt_format_api::stream::{
    ColourInfo, ColourOutput, ColourTarget, HdrMetadata, MATRIX_IDENTITY, Orientation, UNSPECIFIED,
};
use lt_format_api::{Limit, ProviderError};

use super::colour::ColourMap;
use super::convert::{Converter, Layout, Source, Threads, is_rgb, raw_code};
use super::orient::{square_size, turn_bgra};
use super::units::fit_box;

/// Pictures smaller than this are colour-mapped on the calling thread.
const PARALLEL_PIXELS: usize = 256 * 1024;

/// Most threads a stream's colour-mapped picture is spread over.
const MAX_THREADS: usize = 8;

/// What the pictures of one video track need to know about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Track {
    /// The display matrix, normalised.
    pub orientation: Orientation,
    /// The stream's sample aspect ratio, for frames that carry none.
    pub sample_aspect: (i32, i32),
    /// The stream's colour, for frames that leave fields unspecified.
    pub colour: ColourInfo,
    /// Static HDR metadata, which sets the tone curve's peak.
    pub hdr: Option<HdrMetadata>,
}

/// What a worker promises for `target` on a track coded in `colour`.
#[must_use]
pub fn negotiate(
    target: ColourTarget,
    colour: ColourInfo,
    hdr: Option<&HdrMetadata>,
) -> ColourOutput {
    match target {
        ColourTarget::Srgb(curve) => ColourOutput {
            colour: ColourInfo::SRGB,
            tone_map: ColourMap::for_srgb(colour, hdr, curve).and_then(|map| map.tone_map()),
        },
        ColourTarget::Source => ColourOutput {
            colour: ColourInfo {
                matrix: MATRIX_IDENTITY,
                full_range: true,
                ..colour
            },
            tone_map: None,
        },
    }
}

/// A frame's own colour, with unspecified fields taken from the stream.
/// This one answer feeds both libswscale (matrix and range) and the colour
/// map, so the two always read the picture the same way.
///
/// # Safety
///
/// `frame` must point to a valid decoded video frame.
unsafe fn frame_colour(frame: *const AVFrame, stream: ColourInfo) -> ColourInfo {
    let pick = |value: i32, fallback: u8| match u8::try_from(value) {
        Ok(UNSPECIFIED) | Err(_) => fallback,
        Ok(value) => value,
    };
    // SAFETY: the caller guarantees the frame.
    unsafe {
        let range = raw_code(&raw const (*frame).color_range);
        let full_range = if range == AVColorRange::AVCOL_RANGE_JPEG as i32 {
            true
        } else if range == AVColorRange::AVCOL_RANGE_MPEG as i32 {
            false
        } else {
            stream.full_range
        };
        ColourInfo {
            primaries: pick(
                raw_code(&raw const (*frame).color_primaries),
                stream.primaries,
            ),
            transfer: pick(raw_code(&raw const (*frame).color_trc), stream.transfer),
            matrix: pick(raw_code(&raw const (*frame).colorspace), stream.matrix),
            full_range: full_range || is_rgb((*frame).format),
        }
    }
}

/// `rows` rows of `stride` zero bytes, or [`Limit::Memory`] when that much
/// cannot be had: a worker under an address-space cap reports the limit
/// instead of aborting.
///
/// # Errors
///
/// [`ProviderError::LimitExceeded`] when the size overflows or the
/// allocation fails.
pub(super) fn zeroed(stride: usize, rows: usize) -> Result<Vec<u8>, ProviderError> {
    let mut buffer = Vec::new();
    grow_to(&mut buffer, stride.checked_mul(rows))?;
    Ok(buffer)
}

/// Grows `buffer` to `len` bytes, if `len` is known, without aborting when
/// the memory is not there.
fn grow_to(buffer: &mut Vec<u8>, len: Option<usize>) -> Result<(), ProviderError> {
    let memory = || ProviderError::LimitExceeded(Limit::Memory);
    let len = len.ok_or_else(memory)?;
    if let Some(more) = len.checked_sub(buffer.len()) {
        buffer.try_reserve_exact(more).map_err(|_| memory())?;
    }
    buffer.resize(len, 0);
    Ok(())
}

/// Converts the frames of one track.
pub struct Pictures {
    track: Track,
    target: ColourTarget,
    /// Whether scaling and colour mapping may spread over threads.
    threads: Threads,
    converter: Option<Converter>,
    /// The colour map and the frame colour it was made for.
    map: Option<(ColourInfo, Option<ColourMap>)>,
    scratch: Vec<u8>,
    wide: Vec<u8>,
}

impl std::fmt::Debug for Pictures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pictures")
            .field("track", &self.track)
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl Pictures {
    /// Pictures of `track` in `target` colour.
    #[must_use]
    pub const fn new(track: Track, target: ColourTarget) -> Self {
        Self {
            track,
            target,
            threads: Threads::Cpus,
            converter: None,
            map: None,
            scratch: Vec::new(),
            wide: Vec::new(),
        }
    }

    /// The same, scaling and mapping colour on the calling thread only: for
    /// a single picture, where starting threads costs more than they save.
    /// Each thread also reserves a stack, and each that allocates a malloc
    /// arena, in the address space a worker's cap counts.
    #[must_use]
    pub const fn single_threaded(mut self) -> Self {
        self.threads = Threads::One;
        self
    }

    /// The displayed size of `frame` fitted into `max_box`, never enlarged.
    ///
    /// # Safety
    ///
    /// `frame` must point to a valid decoded video frame.
    #[must_use]
    pub unsafe fn fitted(&self, frame: *const AVFrame, max_box: (u32, u32)) -> (u32, u32) {
        // SAFETY: the caller guarantees the frame.
        let (width, height, aspect) = unsafe {
            (
                u32::try_from((*frame).width).unwrap_or(0),
                u32::try_from((*frame).height).unwrap_or(0),
                (*frame).sample_aspect_ratio,
            )
        };
        let aspect = if aspect.num > 0 && aspect.den > 0 {
            (aspect.num, aspect.den)
        } else {
            self.track.sample_aspect
        };
        let (square_w, square_h) = square_size(width, height, aspect);
        let (shown_w, shown_h) = self.track.orientation.display_size(square_w, square_h);
        fit_box(shown_w, shown_h, max_box.0, max_box.1)
    }

    /// Renders `frame` at `width` by `height` (a size [`Pictures::fitted`]
    /// returned) into `dst`, rows `stride` bytes apart.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Unsupported`] for a picture libswscale cannot read,
    /// [`ProviderError::OutputRejected`] when `dst` is too small.
    ///
    /// # Safety
    ///
    /// `frame` must point to a valid decoded video frame.
    pub unsafe fn render(
        &mut self,
        frame: *const AVFrame,
        width: u32,
        height: u32,
        dst: &mut [u8],
        stride: usize,
    ) -> Result<(), ProviderError> {
        let fits = (width as usize)
            .checked_mul(4)
            .zip(stride.checked_mul(height as usize))
            .is_some_and(|(row, needed)| stride >= row && dst.len() >= needed);
        if !fits {
            return Err(ProviderError::OutputRejected(
                "the destination is smaller than the picture".into(),
            ));
        }
        // SAFETY: the caller guarantees the frame.
        let colour = unsafe { frame_colour(frame, self.track.colour) };
        // SAFETY: as above.
        let source = unsafe { Source::of(frame, colour) };
        let orientation = self.track.orientation;
        // The size before the turn.
        let (coded_w, coded_h) = orientation.display_size(width, height);
        let upright = orientation == Orientation::UPRIGHT;
        let mapped = self.colour_map(colour);
        let layout = if mapped { Layout::Rgb48 } else { Layout::Bgra };
        let converter = converter_for(
            &mut self.converter,
            source,
            coded_w,
            coded_h,
            layout,
            self.threads,
        )?;
        let map = self.map.as_ref().and_then(|(_, map)| map.as_ref());
        let (w, h) = (coded_w as usize, coded_h as usize);
        let pixels = w.checked_mul(h);
        match map {
            None if upright => {
                // SAFETY: `frame` is the frame `converter` was made for.
                unsafe { converter.convert(frame, dst, stride) }
            }
            None => {
                grow_to(&mut self.scratch, pixels.and_then(|n| n.checked_mul(4)))?;
                // SAFETY: as above.
                unsafe { converter.convert(frame, &mut self.scratch, w * 4) }?;
                turn_bgra(
                    &self.scratch,
                    w * 4,
                    coded_w,
                    coded_h,
                    orientation,
                    dst,
                    stride,
                );
                Ok(())
            }
            Some(map) => {
                let wide = pixels.and_then(|n| n.checked_mul(Layout::Rgb48.bytes()));
                grow_to(&mut self.wide, wide)?;
                // SAFETY: as above.
                unsafe { converter.convert(frame, &mut self.wide, w * Layout::Rgb48.bytes()) }?;
                if upright {
                    map_rows(map, &self.wide, w, h, dst, stride, self.threads);
                } else {
                    grow_to(&mut self.scratch, pixels.and_then(|n| n.checked_mul(4)))?;
                    map_rows(
                        map,
                        &self.wide,
                        w,
                        h,
                        &mut self.scratch,
                        w * 4,
                        self.threads,
                    );
                    turn_bgra(
                        &self.scratch,
                        w * 4,
                        coded_w,
                        coded_h,
                        orientation,
                        dst,
                        stride,
                    );
                }
                Ok(())
            }
        }
    }

    /// Whether frames of `colour` go through a colour map, building it when
    /// the colour changed.
    fn colour_map(&mut self, colour: ColourInfo) -> bool {
        let ColourTarget::Srgb(curve) = self.target else {
            return false;
        };
        let current = self
            .map
            .as_ref()
            .is_some_and(|(made_for, _)| *made_for == colour);
        if !current {
            self.map = Some((
                colour,
                ColourMap::for_srgb(colour, self.track.hdr.as_ref(), curve),
            ));
        }
        self.map.as_ref().is_some_and(|(_, map)| map.is_some())
    }
}

/// The converter for these pictures, rebuilt when their shape changes.
fn converter_for(
    kept: &mut Option<Converter>,
    source: Source,
    width: u32,
    height: u32,
    layout: Layout,
    threads: Threads,
) -> Result<&mut Converter, ProviderError> {
    let current = kept
        .as_ref()
        .is_some_and(|converter| converter.fits(&source, width, height, layout));
    if !current {
        *kept = Some(Converter::new(source, width, height, layout, threads)?);
    }
    Ok(kept.as_mut().expect("a converter was just made or kept"))
}

/// Maps `height` rows of `width` RGB48 pixels into BGRA rows `stride` apart:
/// on the calling thread for a small picture or [`Threads::One`], else in
/// bands on up to [`MAX_THREADS`] threads.
fn map_rows(
    map: &ColourMap,
    rgb: &[u8],
    width: usize,
    height: usize,
    dst: &mut [u8],
    stride: usize,
    threads: Threads,
) {
    let row_in = width * Layout::Rgb48.bytes();
    let rows = |rows_in: &[u8], rows_out: &mut [u8]| {
        for (row_in_bytes, row_out) in rows_in.chunks(row_in).zip(rows_out.chunks_mut(stride)) {
            map.row(row_in_bytes, row_out, width);
        }
    };
    let rgb = &rgb[..row_in * height];
    let count = match threads {
        Threads::Cpus if width * height >= PARALLEL_PIXELS => {
            std::thread::available_parallelism().map_or(1, |count| count.get().min(MAX_THREADS))
        }
        Threads::Cpus | Threads::One => 1,
    };
    if count == 1 {
        rows(rgb, dst);
        return;
    }
    let band = height.div_ceil(count).max(1);
    std::thread::scope(|scope| {
        for (rows_in, rows_out) in rgb.chunks(row_in * band).zip(dst.chunks_mut(stride * band)) {
            scope.spawn(move || rows(rows_in, rows_out));
        }
    });
}

#[cfg(test)]
mod tests {
    use ffmpeg_next::format::Pixel;
    use ffmpeg_next::frame;
    use lt_format_api::stream::{PRIMARIES_BT2020, TRANSFER_PQ, ToneMap};

    use super::*;

    fn track(orientation: Orientation, colour: ColourInfo) -> Track {
        Track {
            orientation,
            sample_aspect: (1, 1),
            colour,
            hdr: None,
        }
    }

    const SDR: ColourInfo = ColourInfo {
        primaries: 1,
        transfer: 1,
        matrix: 1,
        full_range: false,
    };

    const HDR: ColourInfo = ColourInfo {
        primaries: PRIMARIES_BT2020,
        transfer: TRANSFER_PQ,
        matrix: 9,
        full_range: false,
    };

    /// A YUV picture whose left half is black and right half white.
    fn halves(width: u32, height: u32) -> frame::Video {
        let mut picture = frame::Video::new(Pixel::YUV420P, width, height);
        let stride = picture.stride(0);
        for row in 0..height as usize {
            for column in 0..width as usize {
                picture.data_mut(0)[row * stride + column] =
                    if column < width as usize / 2 { 16 } else { 235 };
            }
        }
        for plane in 1..3 {
            picture.data_mut(plane).fill(128);
        }
        picture
    }

    fn render(
        pictures: &mut Pictures,
        picture: &frame::Video,
        max: (u32, u32),
    ) -> (u32, u32, Vec<u8>) {
        // SAFETY: `picture` is a valid frame this test made.
        let (w, h) = unsafe { pictures.fitted(picture.as_ptr(), max) };
        let mut out = vec![0_u8; w as usize * h as usize * 4];
        // SAFETY: as above.
        unsafe { pictures.render(picture.as_ptr(), w, h, &mut out, w as usize * 4) }.unwrap();
        (w, h, out)
    }

    fn luma(pixel: &[u8]) -> u8 {
        pixel[1]
    }

    #[test]
    fn an_upright_sdr_picture_converts_straight_into_place() {
        let mut pictures = Pictures::new(track(Orientation::UPRIGHT, SDR), ColourTarget::default());
        let (w, h, out) = render(&mut pictures, &halves(64, 32), (64, 64));
        assert_eq!((w, h), (64, 32));
        assert!(luma(&out[..4]) < 20 && luma(&out[60 * 4..]) > 235);
        assert!(format!("{pictures:?}").contains("Pictures"));
    }

    #[test]
    fn a_turned_picture_arrives_upright_and_fitted() {
        let turned = Orientation {
            quarter_turns: 1,
            mirrored: false,
        };
        let mut pictures = Pictures::new(track(turned, SDR), ColourTarget::default());
        let (w, h, out) = render(&mut pictures, &halves(64, 32), (16, 64));
        // 64×32 turned is 32×64, fitted into 16×64: 16×32.
        assert_eq!((w, h), (16, 32));
        // A clockwise turn puts the coded left (black) half at the top.
        assert!(luma(&out[..4]) < 20, "{:?}", &out[..4]);
        assert!(luma(&out[(31 * 16) * 4..]) > 235);
    }

    #[test]
    fn an_hdr_picture_is_tone_mapped_and_can_be_left_alone() {
        let mut mapped = Pictures::new(
            track(Orientation::UPRIGHT, HDR),
            ColourTarget::Srgb(ToneMap::Bt2390),
        );
        let picture = halves(64, 32);
        let (_, _, sdr) = render(&mut mapped, &picture, (64, 32));
        let mut source = Pictures::new(track(Orientation::UPRIGHT, HDR), ColourTarget::Source);
        let (_, _, pq) = render(&mut source, &picture, (64, 32));
        // Full PQ white is 10 000 cd/m²: mapped to SDR white, left alone it is
        // white in PQ code values too; mid-grey code values differ.
        assert!(luma(&sdr[60 * 4..]) > 250 && luma(&pq[60 * 4..]) > 250);
        assert!(luma(&sdr[..4]) < 5);
        // A turned HDR picture goes through both stages.
        let turned = Orientation {
            quarter_turns: 2,
            mirrored: true,
        };
        let mut both = Pictures::new(track(turned, HDR), ColourTarget::Srgb(ToneMap::Hable));
        let (w, h, out) = render(&mut both, &picture, (64, 32));
        assert_eq!((w, h), (64, 32));
        // Mirrored and turned twice is a vertical flip: black stays left.
        assert!(luma(&out[..4]) < 5 && luma(&out[60 * 4..]) > 200);
        // A large picture maps on several threads with the same result.
        let big = halves(1024, 512);
        let (w, _, out) = render(&mut mapped, &big, (1024, 512));
        assert!(luma(&out[..4]) < 5 && luma(&out[(w as usize - 1) * 4..]) > 250);
    }

    #[test]
    fn a_single_picture_is_scaled_and_mapped_on_the_calling_thread() {
        let picture = halves(1024, 512);
        let mut single = Pictures::new(track(Orientation::UPRIGHT, HDR), ColourTarget::default())
            .single_threaded();
        let (_, _, alone) = render(&mut single, &picture, (1024, 512));
        let converter = single.converter.as_ref().expect("a converter was made");
        assert_eq!(converter.threads(), 1);
        let mut stream = Pictures::new(track(Orientation::UPRIGHT, HDR), ColourTarget::default());
        let (_, _, spread) = render(&mut stream, &picture, (1024, 512));
        assert!(alone == spread, "threads change nothing in the picture");
        let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        let pool = stream
            .converter
            .as_ref()
            .expect("a converter was made")
            .threads();
        assert!(
            cpus == 1 || pool > 1,
            "a stream's converter has {pool} threads"
        );
    }

    #[test]
    fn negotiation_reports_the_curve_only_for_hdr() {
        let sdr = negotiate(ColourTarget::default(), SDR, None);
        assert_eq!(
            sdr,
            ColourOutput {
                colour: ColourInfo::SRGB,
                tone_map: None
            }
        );
        let hdr = negotiate(ColourTarget::Srgb(ToneMap::Hable), HDR, None);
        assert_eq!(hdr.tone_map, Some(ToneMap::Hable));
        let source = negotiate(ColourTarget::Source, HDR, None);
        assert_eq!(source.colour.transfer, TRANSFER_PQ);
        assert_eq!(source.colour.matrix, MATRIX_IDENTITY);
        assert!(source.colour.full_range && source.tone_map.is_none());
    }

    #[test]
    fn a_small_destination_is_refused() {
        let mut pictures = Pictures::new(track(Orientation::UPRIGHT, SDR), ColourTarget::default());
        let picture = halves(16, 16);
        let mut out = vec![0_u8; 16];
        // SAFETY: `picture` is a valid frame this test made.
        let refused = unsafe { pictures.render(picture.as_ptr(), 16, 16, &mut out, 64) };
        assert!(matches!(refused, Err(ProviderError::OutputRejected(_))));
    }

    #[test]
    fn frames_fill_unspecified_colour_from_the_stream() {
        let picture = halves(16, 16);
        // SAFETY: `picture` is a valid frame this test made.
        let colour = unsafe { frame_colour(picture.as_ptr(), HDR) };
        assert_eq!(colour, HDR);
        let mut anamorphic = track(Orientation::UPRIGHT, SDR);
        anamorphic.sample_aspect = (2, 1);
        let pictures = Pictures::new(anamorphic, ColourTarget::default());
        // SAFETY: as above.
        assert_eq!(
            unsafe { pictures.fitted(picture.as_ptr(), (100, 100)) },
            (32, 16)
        );
    }

    #[test]
    fn the_converter_and_the_colour_map_resolve_matrix_and_range_alike() {
        // A frame that says nothing takes the container's matrix and range.
        let full_hdr = ColourInfo {
            full_range: true,
            ..HDR
        };
        let picture = halves(16, 16);
        // SAFETY: `picture` is a valid frame this test made.
        let (colour, source) = unsafe {
            let colour = frame_colour(picture.as_ptr(), full_hdr);
            (colour, Source::of(picture.as_ptr(), colour))
        };
        assert_eq!(colour, full_hdr);
        assert_eq!((source.colour_space, source.full_range), (9, true));
        // A frame's own range wins over the container, either way.
        let unknown = ColourInfo {
            primaries: UNSPECIFIED,
            transfer: UNSPECIFIED,
            matrix: UNSPECIFIED,
            full_range: false,
        };
        for (range, container, full) in [
            (AVColorRange::AVCOL_RANGE_JPEG, unknown, true),
            (AVColorRange::AVCOL_RANGE_MPEG, full_hdr, false),
        ] {
            let mut ranged = halves(16, 16);
            // SAFETY: as above; the frame is this test's own.
            let (colour, source) = unsafe {
                (*ranged.as_mut_ptr()).color_range = range;
                let colour = frame_colour(ranged.as_ptr(), container);
                (colour, Source::of(ranged.as_ptr(), colour))
            };
            assert_eq!(colour.full_range, full, "{range:?}");
            assert_eq!(source.full_range, full, "{range:?}");
            assert_eq!(i32::from(colour.matrix), source.colour_space);
        }
        // RGB pictures are full range whatever the container says.
        let rgb = frame::Video::new(Pixel::RGB24, 8, 8);
        // SAFETY: as above.
        assert!(unsafe { frame_colour(rgb.as_ptr(), SDR) }.full_range);
    }

    #[test]
    fn reserved_frame_colour_codes_fall_back_without_loading_the_enums() {
        let mut picture = halves(16, 16);
        let full_hdr = ColourInfo {
            full_range: true,
            ..HDR
        };
        // SAFETY: the frame is this test's own; each field is a 32-bit C
        // enum, written as the integer a hostile stream could set.
        let mut read = |primaries: i32, transfer: i32, matrix: i32, range: i32| unsafe {
            let frame = picture.as_mut_ptr();
            (&raw mut (*frame).color_primaries)
                .cast::<i32>()
                .write(primaries);
            (&raw mut (*frame).color_trc).cast::<i32>().write(transfer);
            (&raw mut (*frame).colorspace).cast::<i32>().write(matrix);
            (&raw mut (*frame).color_range).cast::<i32>().write(range);
            frame_colour(frame, full_hdr)
        };
        // Past the table: the stream's colour and range.
        assert_eq!(read(999, 999, -7, 999), full_hdr);
        // Reserved but in range: kept as code points; the range falls back.
        let reserved = read(15, 21, 15, 3);
        assert_eq!(
            (reserved.primaries, reserved.transfer, reserved.matrix),
            (15, 21, 15)
        );
        assert!(reserved.full_range);
        assert!(!read(1, 1, 1, AVColorRange::AVCOL_RANGE_MPEG as i32).full_range);
    }

    #[test]
    fn sizes_that_overflow_are_refused_not_wrapped() {
        let mut pictures = Pictures::new(track(Orientation::UPRIGHT, SDR), ColourTarget::default());
        let picture = halves(16, 16);
        let mut out = vec![0_u8; 64];
        for (width, height, stride) in [
            (u32::MAX, u32::MAX, usize::MAX),
            (2_000_000_000, 2_000_000_000, 8_000_000_000),
            (16, 16, usize::MAX / 8),
        ] {
            // SAFETY: `picture` is a valid frame this test made.
            let refused =
                unsafe { pictures.render(picture.as_ptr(), width, height, &mut out, stride) };
            assert!(
                matches!(refused, Err(ProviderError::OutputRejected(_))),
                "{width}x{height} at {stride}"
            );
        }
        let mut buffer = vec![1_u8; 4];
        assert_eq!(
            grow_to(&mut buffer, None),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        );
        assert_eq!(
            grow_to(&mut buffer, Some(usize::MAX)),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        );
        assert_eq!(
            zeroed(usize::MAX, 2),
            Err(ProviderError::LimitExceeded(Limit::Memory))
        );
        grow_to(&mut buffer, Some(8)).unwrap();
        assert_eq!(buffer, [1, 1, 1, 1, 0, 0, 0, 0]);
        grow_to(&mut buffer, Some(2)).unwrap();
        assert_eq!(buffer, [1, 1]);
    }
}
