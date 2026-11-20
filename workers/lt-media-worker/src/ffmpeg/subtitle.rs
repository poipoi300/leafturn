//! The subtitle decoder thread: text cues with their markup removed. Bitmap
//! subtitles are not supported; the host paints text.

use ffmpeg_next::codec::decoder;
use ffmpeg_next::codec::subtitle::Rect;
use ffmpeg_next::{Error as FfError, Rational, Subtitle, codec};
use lt_format_api::ProviderError;

use super::units::{plain_text, to_us};
use super::{Flush, Item, Shared, Track};

struct Opened {
    index: usize,
    decoder: decoder::Subtitle,
    time_base: (i32, i32),
}

struct Epoch {
    serial: u64,
    generation: u32,
    target_us: i64,
    exact: bool,
}

pub(super) fn run(shared: &Shared, start_us: i64) {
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
                    cues(shared, open, &epoch, start_us, &packet);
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
    // The decoder reports the packet time in microseconds and the display
    // window in milliseconds from it.
    let base = decoded
        .pts()
        .or_else(|| {
            packet
                .pts()
                .and_then(|pts| to_us(pts, track.time_base.0, track.time_base.1))
        })
        .map_or(0, |pts| pts - container_start_us);
    let start_us = base + i64::from(decoded.start()) * 1000;
    let window_us = match decoded.end() {
        0 | u32::MAX => to_us(packet.duration(), track.time_base.0, track.time_base.1).unwrap_or(0),
        end => i64::from(end) * 1000 - i64::from(decoded.start()) * 1000,
    };
    let end_us = start_us + window_us.max(1);
    if epoch.exact && end_us <= epoch.target_us {
        return;
    }
    shared
        .output
        .subtitle(epoch.generation, start_us, end_us, text);
}
