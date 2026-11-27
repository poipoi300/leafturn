//! The subtitle decoder thread: text cues with their markup removed, and
//! bitmap cues (PGS, DVD, DVB) as straight-alpha BGRA pictures on the
//! subtitle's canvas. The host paints both.

use ffmpeg_next::codec::decoder;
use ffmpeg_next::codec::subtitle::Rect;
use ffmpeg_next::{Error as FfError, Rational, Subtitle, codec};
use lt_format_api::ProviderError;
use lt_format_api::stream::{BitmapCue, BitmapRect, SubtitleForm};

use super::bitmap::{MAX_RECTS, fit_to_wire, index_bytes, paletted_to_bgra, sampling_step};
use super::meta::subtitle_form;
use super::units::{plain_text, to_us};
use super::{Flush, Item, Shared, Track};

struct Opened {
    index: usize,
    decoder: decoder::Subtitle,
    time_base: (i32, i32),
    form: SubtitleForm,
}

struct Epoch {
    serial: u64,
    generation: u32,
    target_us: i64,
    exact: bool,
}

/// Runs the thread; bitmap cues without a canvas of their own are placed on
/// `canvas`, the video's coded size.
pub(super) fn run(shared: &Shared, start_us: i64, canvas: (u32, u32)) {
    let mut track: Option<Opened> = None;
    let mut epoch = Epoch {
        serial: 0,
        generation: 0,
        target_us: 0,
        exact: false,
    };
    while let Some(item) = shared.subtitle.pop() {
        if shared.stopping() {
            return;
        }
        match item {
            Item::Flush(flush) => {
                if let Err(error) = begin(&mut track, &mut epoch, &flush) {
                    shared.output.fail(error);
                    return;
                }
                shared.flushed(flush.serial);
            }
            Item::Packet { serial, packet } => {
                if serial != epoch.serial {
                    continue;
                }
                if let Some(open) = &mut track {
                    cues(shared, open, &epoch, start_us, canvas, &packet);
                }
            }
            // Cues do not hold a generation open.
            Item::Eof { .. } => {}
        }
    }
}

fn begin(
    track: &mut Option<Opened>,
    epoch: &mut Epoch,
    flush: &Flush,
) -> Result<(), ProviderError> {
    *epoch = Epoch {
        serial: flush.serial,
        generation: flush.generation,
        target_us: flush.target_us,
        exact: flush.exact,
    };
    match &flush.track {
        None => *track = None,
        Some(wanted) => match track {
            Some(open) if open.index == wanted.index => open.decoder.flush(),
            _ => *track = Some(open(wanted)?),
        },
    }
    Ok(())
}

fn open(track: &Track) -> Result<Opened, ProviderError> {
    let unsupported = |_: FfError| ProviderError::Unsupported;
    let context = codec::Context::from_parameters(track.parameters.clone()).map_err(unsupported)?;
    let mut decoder = context.decoder();
    decoder.set_packet_time_base(Rational::new(track.time_base.0, track.time_base.1));
    Ok(Opened {
        index: track.index,
        decoder: decoder.subtitle().map_err(unsupported)?,
        time_base: track.time_base,
        form: subtitle_form(track.parameters.id()),
    })
}

/// A decoded subtitle that frees FFmpeg's rectangles when it drops:
/// `ffmpeg-next`'s own `Subtitle` frees nothing, so every decode would leak.
struct Decoded(Subtitle);

impl Drop for Decoded {
    fn drop(&mut self) {
        // SAFETY: the subtitle is either zeroed (never decoded into) or filled
        // by the decoder, and `avsubtitle_free` accepts both; nothing else
        // frees it.
        unsafe { ffmpeg_next::ffi::avsubtitle_free(self.0.as_mut_ptr()) };
    }
}

/// Decodes one packet and sends its cue.
fn cues(
    shared: &Shared,
    track: &mut Opened,
    epoch: &Epoch,
    container_start_us: i64,
    canvas: (u32, u32),
    packet: &ffmpeg_next::Packet,
) {
    let mut decoded = Decoded(Subtitle::new());
    match track.decoder.decode(packet, &mut decoded.0) {
        Ok(true) => {}
        Ok(false) => return,
        Err(_) => {
            shared.output.count(0, 1);
            return;
        }
    }
    let decoded = &decoded.0;
    // The decoder reports the packet time in microseconds and the display
    // window in milliseconds from it.
    let base = decoded
        .pts()
        .or_else(|| {
            packet
                .pts()
                .and_then(|pts| to_us(pts, track.time_base.0, track.time_base.1))
        })
        .map_or(0, |pts| pts.saturating_sub(container_start_us));
    let start_us = cue_start(base, decoded.start());
    if track.form == SubtitleForm::Bitmap {
        bitmap_cue(shared, track, epoch, start_us, canvas, decoded);
        return;
    }
    let text = decoded
        .rects()
        .filter_map(|rect| match rect {
            Rect::Ass(ass) => Some(plain_text(ass.get())),
            Rect::Text(text) => Some(plain_text(text.get())),
            Rect::Bitmap(_) | Rect::None(_) => None,
        })
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        return;
    }
    let packet_us = to_us(packet.duration(), track.time_base.0, track.time_base.1).unwrap_or(0);
    let end_us = text_end(start_us, decoded.start(), decoded.end(), packet_us);
    if epoch.exact && end_us <= epoch.target_us {
        return;
    }
    shared
        .output
        .subtitle(epoch.generation, start_us, end_us, text);
}

/// Sends a decoded bitmap event, which replaces what showed before it; one
/// without pictures clears the screen.
fn bitmap_cue(
    shared: &Shared,
    track: &Opened,
    epoch: &Epoch,
    start_us: i64,
    canvas: (u32, u32),
    decoded: &Subtitle,
) {
    let paletted: Vec<Paletted<'_>> = decoded
        .rects()
        .filter_map(|rect| match rect {
            // SAFETY: a bitmap rectangle's first plane holds `h` rows of
            // `linesize[0]` indices and its second the palette of
            // `nb_colors` 32-bit entries, as `AVSubtitleRect` documents;
            // `decoded` outlives the views.
            Rect::Bitmap(bitmap) => unsafe { Paletted::of(bitmap.as_ptr()) },
            _ => None,
        })
        .take(MAX_RECTS)
        .collect();
    let sizes: Vec<_> = paletted
        .iter()
        .map(|rect| (rect.width, rect.height))
        .collect();
    let step = sampling_step(&sizes);
    let rects: Vec<BitmapRect> = paletted
        .iter()
        .filter_map(|rect| rect.expand(step))
        .collect();
    let end_us = bitmap_end(start_us, decoded.start(), decoded.end());
    if epoch.exact && end_us <= epoch.target_us {
        return;
    }
    // SAFETY: the decoder context is valid while the track is open.
    let own = unsafe {
        let raw = track.decoder.as_ptr();
        (
            u32::try_from((*raw).width).unwrap_or(0),
            u32::try_from((*raw).height).unwrap_or(0),
        )
    };
    let (mut width, mut height) = if own.0 > 0 && own.1 > 0 { own } else { canvas };
    // Sampled rectangles sit on a canvas sampled alike.
    let step = u32::try_from(step).unwrap_or(u32::MAX);
    (width, height) = (width.div_ceil(step), height.div_ceil(step));
    for rect in &rects {
        width = width.max(rect.x.saturating_add(rect.width));
        height = height.max(rect.y.saturating_add(rect.height));
    }
    let mut cue = BitmapCue {
        generation: epoch.generation,
        start_us,
        end_us,
        canvas_width: width.max(1),
        canvas_height: height.max(1),
        rects,
    };
    fit_to_wire(&mut cue);
    shared.output.bitmap_subtitle(cue);
}

/// A paletted rectangle as the decoder left it, before it is expanded.
struct Paletted<'a> {
    x: u32,
    y: u32,
    width: usize,
    height: usize,
    stride: usize,
    indices: &'a [u8],
    palette: &'a [u32],
}

impl Paletted<'_> {
    /// A view of one decoded bitmap rectangle, or `None` for an empty or
    /// broken one.
    ///
    /// # Safety
    ///
    /// `rect` must point to a decoded bitmap `AVSubtitleRect` that outlives
    /// the view.
    unsafe fn of<'a>(rect: *const ffmpeg_next::ffi::AVSubtitleRect) -> Option<Paletted<'a>> {
        // SAFETY: the caller guarantees the rectangle; both slices cover
        // memory the decoder allocated for it, and their lengths are
        // checked not to overflow.
        unsafe {
            let r = &*rect;
            let (x, y, width, height) = (
                u32::try_from(r.x).ok()?,
                u32::try_from(r.y).ok()?,
                usize::try_from(r.w).ok().filter(|w| *w > 0)?,
                usize::try_from(r.h).ok().filter(|h| *h > 0)?,
            );
            let stride = usize::try_from(r.linesize[0])
                .ok()
                .filter(|s| *s >= width)?;
            let colours = usize::try_from(r.nb_colors).ok()?.min(256);
            if r.data[0].is_null() || (colours > 0 && r.data[1].is_null()) {
                return None;
            }
            let indices =
                std::slice::from_raw_parts(r.data[0], index_bytes(stride, width, height)?);
            let palette = if colours == 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts(r.data[1].cast::<u32>(), colours)
            };
            Some(Paletted {
                x,
                y,
                width,
                height,
                stride,
                indices,
                palette,
            })
        }
    }

    /// The rectangle in BGRA, taking every `step`th pixel both ways, on a
    /// canvas sampled alike.
    fn expand(&self, step: usize) -> Option<BitmapRect> {
        let sampled = |value: u32| value / u32::try_from(step).unwrap_or(u32::MAX);
        Some(BitmapRect {
            x: sampled(self.x),
            y: sampled(self.y),
            width: u32::try_from(self.width.div_ceil(step)).ok()?,
            height: u32::try_from(self.height.div_ceil(step)).ok()?,
            bgra: paletted_to_bgra(
                self.indices,
                self.stride,
                self.width,
                self.height,
                self.palette,
                step,
            ),
        })
    }
}

/// Where a cue starts: `start_ms` after the packet time `base_us`.
fn cue_start(base_us: i64, start_ms: u32) -> i64 {
    base_us.saturating_add(i64::from(start_ms) * 1000)
}

/// Where a text cue ends: its own window, or the packet's duration
/// `packet_us` when the decoder gives none, and never before it starts.
fn text_end(start_us: i64, start_ms: u32, end_ms: u32, packet_us: i64) -> i64 {
    let window_us = match end_ms {
        0 | u32::MAX => packet_us,
        end => (i64::from(end) - i64::from(start_ms)) * 1000,
    };
    start_us.saturating_add(window_us.max(1))
}

/// Where a bitmap cue ends: its own window, or never until the next cue
/// replaces it.
fn bitmap_end(start_us: i64, start_ms: u32, end_ms: u32) -> i64 {
    match end_ms {
        0 | u32::MAX => i64::MAX,
        end => start_us.saturating_add((i64::from(end) - i64::from(start_ms)).max(1) * 1000),
    }
}

#[cfg(test)]
mod time_tests {
    use super::*;

    #[test]
    fn cue_times_saturate_on_hostile_timestamps() {
        assert_eq!(cue_start(1_000, 2), 3_000);
        assert_eq!(cue_start(i64::MAX, u32::MAX), i64::MAX);
        assert_eq!(text_end(1_000, 0, 2, 0), 3_000);
        assert_eq!(text_end(1_000, 0, 0, 500), 1_500);
        assert_eq!(text_end(1_000, 5, 2, 0), 1_001);
        assert_eq!(text_end(i64::MAX, 0, 2, 0), i64::MAX);
        assert_eq!(text_end(i64::MAX - 1, 0, u32::MAX, i64::MAX), i64::MAX);
        assert_eq!(text_end(i64::MIN, 0, u32::MAX, i64::MIN), i64::MIN + 1);
        assert_eq!(bitmap_end(1_000, 0, 0), i64::MAX);
        assert_eq!(bitmap_end(1_000, 0, 2), 3_000);
        assert_eq!(bitmap_end(i64::MAX - 5, 0, 2), i64::MAX);
        assert_eq!(bitmap_end(i64::MIN, 9, 2), i64::MIN + 1000);
    }
}
