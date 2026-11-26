//! The poster: the one picture a video shows as its page until playback
//! starts, decoded without the stream machinery.
//!
//! The poster is the first picture at the keyframe before a tenth of the
//! way in, which skips a fade from black or a title card. Taking the
//! keyframe rather than the exact time costs one picture's decode however
//! long the group of pictures is, and keeps the decoder's memory to the few
//! frames that picture needs.

use ffmpeg_next::codec::decoder;
use ffmpeg_next::{Error as FfError, Packet, Rational, codec, frame};
use lt_format_api::ProviderError;
use lt_format_api::stream::ColourTarget;

use super::picture::{self, Pictures};
use super::{MAX_CONSECUTIVE_BAD_PACKETS, Opened, VideoStream};

/// The latest the poster is taken, however long the video.
pub const MAX_POSTER_US: i64 = 5_000_000;

/// Video packets after the seek that may fail to produce a picture before
/// the video is declared undecodable: an open group of pictures drops its
/// leading pictures, and a decoder may hold a few packets back.
const MAX_PACKETS_WITHOUT_PICTURE: u32 = 512;

/// Where the poster is taken in a video of `duration_us`.
#[must_use]
pub fn poster_time(duration_us: Option<i64>) -> i64 {
    duration_us
        .filter(|duration| *duration > 0)
        .map_or(0, |duration| (duration / 10).min(MAX_POSTER_US))
}

/// A single-threaded decoder for `stream`: frame threads would hold a frame
/// each, and one picture gains nothing from them.
fn open(stream: &VideoStream) -> Result<decoder::Video, ProviderError> {
    let unsupported = |_: FfError| ProviderError::Unsupported;
    let mut context =
        codec::Context::from_parameters(stream.track.parameters.clone()).map_err(unsupported)?;
    // SAFETY: the context is allocated and not yet opened, which is when
    // these fields may be set.
    unsafe {
        let raw = context.as_mut_ptr();
        (*raw).thread_count = 1;
        (*raw).thread_type = ffmpeg_next::ffi::FF_THREAD_SLICE;
    }
    let mut decoder = context.decoder();
    decoder.set_packet_time_base(Rational::new(
        stream.track.time_base.0,
        stream.track.time_base.1,
    ));
    decoder.video().map_err(unsupported)
}

/// Decodes the poster of the container in `opened`, from the keyframe at
/// or before `target_us`. Reads the container from there on, so each
/// poster needs its own open.
///
/// # Errors
///
/// [`ProviderError::Unsupported`] without a decodable video stream,
/// [`ProviderError::Corrupt`] when the container cannot be read or no
/// picture decodes.
pub(super) fn decode(opened: &mut Opened, target_us: i64) -> Result<frame::Video, ProviderError> {
    let stream = opened.video.as_ref().ok_or(ProviderError::Unsupported)?;
    let mut decoder = open(stream)?;
    let index = stream.track.index;
    if opened.seekable && target_us > 0 {
        let at = target_us.saturating_add(opened.start_us);
        opened
            .input
            .seek(at, ..at)
            .map_err(|error| ProviderError::Corrupt(format!("seek to {at} us: {error}")))?;
    }
    let mut picture = frame::Video::empty();
    let mut bad = 0;
    let mut waiting = 0;
    loop {
        let mut packet = Packet::empty();
        match packet.read(&mut opened.input) {
            Ok(()) => {
                bad = 0;
                if packet.stream() != index {
                    continue;
                }
                // A damaged packet is skipped, as the stream decoder skips
                // it. A decoder that refuses a packet until its picture is
                // taken has that picture ready below.
                let _ = decoder.send_packet(&packet);
                if decoder.receive_frame(&mut picture).is_ok() {
                    return Ok(picture);
                }
                waiting += 1;
                if waiting > MAX_PACKETS_WITHOUT_PICTURE {
                    return Err(ProviderError::Corrupt(format!(
                        "no picture after {MAX_PACKETS_WITHOUT_PICTURE} video packets"
                    )));
                }
            }
            Err(FfError::Eof) => {
                // The decoder refuses a second end of stream; nothing is lost.
                let _ = decoder.send_eof();
                return decoder
                    .receive_frame(&mut picture)
                    .map(|()| picture)
                    .map_err(|_| ProviderError::Corrupt("the video has no picture".into()));
            }
            Err(FfError::InvalidData) => {
                bad += 1;
                if bad > MAX_CONSECUTIVE_BAD_PACKETS {
                    return Err(ProviderError::Corrupt(
                        "too many unreadable packets in a row".into(),
                    ));
                }
            }
            // A read error latches in the IO context; there is nothing to retry.
            Err(other) => return Err(ProviderError::Corrupt(other.to_string())),
        }
    }
}

/// Renders `picture` of a track with `pictures` upright, with square pixels
/// and in sRGB at `width` by `height`, as tightly packed RGBA rows.
///
/// # Errors
///
/// What [`Pictures::render`] reports.
pub(super) fn rgba(
    pictures: picture::Track,
    picture: &frame::Video,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, ProviderError> {
    let stride = width as usize * 4;
    let mut pixels = vec![0; stride * height as usize];
    let mut pictures = Pictures::new(pictures, ColourTarget::default()).single_threaded();
    // SAFETY: `picture` is a decoded video frame for the life of the call.
    unsafe { pictures.render(picture.as_ptr(), width, height, &mut pixels, stride) }?;
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_poster_is_a_tenth_of_the_way_in_and_never_late() {
        assert_eq!(poster_time(None), 0);
        assert_eq!(poster_time(Some(0)), 0);
        assert_eq!(poster_time(Some(-5)), 0);
        assert_eq!(poster_time(Some(4_000_000)), 400_000);
        assert_eq!(poster_time(Some(3_600_000_000)), MAX_POSTER_US);
    }
}
