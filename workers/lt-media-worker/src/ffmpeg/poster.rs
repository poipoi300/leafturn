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

use super::picture::{self, Pictures, zeroed};
use super::{MAX_CONSECUTIVE_BAD_PACKETS, Opened, VideoStream, limit_pixels};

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
    limit_pixels(&mut context);
    let mut decoder = context.decoder();
    decoder.set_packet_time_base(Rational::new(
        stream.track.time_base.0,
        stream.track.time_base.1,
    ));
    decoder.video().map_err(unsupported)
}

/// What the poster needs of a decoder.
trait PictureDecoder {
    fn send_packet(&mut self, packet: &Packet) -> Result<(), FfError>;
    fn send_eof(&mut self) -> Result<(), FfError>;
    fn receive_frame(&mut self, picture: &mut frame::Video) -> Result<(), FfError>;
}

impl PictureDecoder for decoder::Video {
    fn send_packet(&mut self, packet: &Packet) -> Result<(), FfError> {
        decoder::Opened::send_packet(self, packet)
    }

    fn send_eof(&mut self) -> Result<(), FfError> {
        decoder::Opened::send_eof(self)
    }

    fn receive_frame(&mut self, picture: &mut frame::Video) -> Result<(), FfError> {
        decoder::Opened::receive_frame(self, picture)
    }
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
    let input = &mut opened.input;
    first_picture(&mut |packet| packet.read(input), &mut decoder, index)
}

/// The first picture `decoder` makes from the packets of stream `index`
/// that `read` fills in.
fn first_picture(
    read: &mut dyn FnMut(&mut Packet) -> Result<(), FfError>,
    decoder: &mut impl PictureDecoder,
    index: usize,
) -> Result<frame::Video, ProviderError> {
    let mut picture = frame::Video::empty();
    let mut bad = 0;
    let mut waiting = 0;
    loop {
        let mut packet = Packet::empty();
        match read(&mut packet) {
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
/// [`ProviderError::LimitExceeded`] when the rows cannot be allocated, and
/// what [`Pictures::render`] reports.
pub(super) fn rgba(
    pictures: picture::Track,
    picture: &frame::Video,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, ProviderError> {
    let stride = (width as usize)
        .checked_mul(4)
        .ok_or(ProviderError::LimitExceeded(lt_format_api::Limit::Memory))?;
    let mut pixels = zeroed(stride, height as usize)?;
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

    use std::collections::VecDeque;

    use lt_format_api::Limit;
    use lt_format_api::stream::{ColourInfo, Orientation};

    /// A decoder that answers from a script: whether each packet, and the
    /// end of the stream, yields a picture.
    struct Scripted {
        picture_after: Option<u32>,
        at_eof: bool,
        sent: u32,
        ended: bool,
    }

    impl PictureDecoder for Scripted {
        fn send_packet(&mut self, _: &Packet) -> Result<(), FfError> {
            self.sent += 1;
            Ok(())
        }

        fn send_eof(&mut self) -> Result<(), FfError> {
            self.ended = true;
            Ok(())
        }

        fn receive_frame(&mut self, _: &mut frame::Video) -> Result<(), FfError> {
            let ready = self.picture_after.is_some_and(|after| self.sent >= after);
            if ready || (self.at_eof && self.ended) {
                Ok(())
            } else {
                Err(FfError::Other {
                    errno: ffmpeg_next::error::EAGAIN,
                })
            }
        }
    }

    fn scripted(picture_after: Option<u32>) -> Scripted {
        Scripted {
            picture_after,
            at_eof: false,
            sent: 0,
            ended: false,
        }
    }

    /// Reads from `script`, a packet of stream `Ok(index)` or an error, and
    /// the end of the stream once it runs out.
    fn reader(
        mut script: VecDeque<Result<usize, FfError>>,
    ) -> impl FnMut(&mut Packet) -> Result<(), FfError> {
        move |packet| match script.pop_front() {
            Some(Ok(index)) => {
                packet.set_stream(index);
                Ok(())
            }
            Some(Err(error)) => Err(error),
            None => Err(FfError::Eof),
        }
    }

    fn corrupt(result: Result<frame::Video, ProviderError>) -> String {
        match result {
            Err(ProviderError::Corrupt(message)) => message,
            other => panic!("expected corrupt, got {:?}", other.map(|_| ())),
        }
    }

    #[test]
    fn the_first_picture_of_the_video_stream_is_the_poster() {
        let mut read = reader(VecDeque::from([Ok(1), Ok(0), Ok(0)]));
        let mut decoder = scripted(Some(2));
        assert!(first_picture(&mut read, &mut decoder, 0).is_ok());
        // The other stream's packet never reached the decoder.
        assert_eq!(decoder.sent, 2);
    }

    #[test]
    fn a_run_of_unreadable_packets_is_corrupt_and_a_good_one_resets_it() {
        let bad = || Err(FfError::InvalidData);
        let mut script: VecDeque<_> = (0..MAX_CONSECUTIVE_BAD_PACKETS).map(|_| bad()).collect();
        script.push_back(Ok(0));
        script.extend((0..=MAX_CONSECUTIVE_BAD_PACKETS).map(|_| bad()));
        let message = corrupt(first_picture(&mut reader(script), &mut scripted(None), 0));
        assert!(message.contains("unreadable"), "{message}");
        // One short of the run, then a picture.
        let mut script: VecDeque<_> = (0..MAX_CONSECUTIVE_BAD_PACKETS).map(|_| bad()).collect();
        script.push_back(Ok(0));
        assert!(first_picture(&mut reader(script), &mut scripted(Some(1)), 0).is_ok());
    }

    #[test]
    fn a_read_error_ends_the_poster_as_corrupt() {
        let script = VecDeque::from([
            Ok(0),
            Err(FfError::Other {
                errno: ffmpeg_next::error::EIO,
            }),
        ]);
        corrupt(first_picture(&mut reader(script), &mut scripted(None), 0));
    }

    #[test]
    fn packets_that_never_make_a_picture_give_up_after_the_limit() {
        let packets = MAX_PACKETS_WITHOUT_PICTURE + 1;
        let script: VecDeque<_> = (0..packets).map(|_| Ok(0)).collect();
        let mut decoder = scripted(None);
        let message = corrupt(first_picture(&mut reader(script), &mut decoder, 0));
        assert!(message.contains("no picture after"), "{message}");
        assert_eq!(decoder.sent, packets);
        // At the limit itself a late picture still counts.
        let script: VecDeque<_> = (0..packets).map(|_| Ok(0)).collect();
        assert!(first_picture(&mut reader(script), &mut scripted(Some(packets)), 0).is_ok());
    }

    #[test]
    fn the_end_of_the_stream_drains_the_decoder_once() {
        let mut held = Scripted {
            at_eof: true,
            ..scripted(None)
        };
        assert!(first_picture(&mut reader(VecDeque::new()), &mut held, 0).is_ok());
        let message = corrupt(first_picture(
            &mut reader(VecDeque::new()),
            &mut scripted(None),
            0,
        ));
        assert!(message.contains("no picture"), "{message}");
    }

    #[test]
    fn a_poster_too_large_to_allocate_is_refused_before_converting() {
        let track = picture::Track {
            orientation: Orientation::UPRIGHT,
            sample_aspect: (1, 1),
            colour: ColourInfo::SRGB,
            hdr: None,
        };
        let picture = frame::Video::new(ffmpeg_next::format::Pixel::YUV420P, 16, 16);
        for (width, height) in [(u32::MAX, u32::MAX), (2_000_000_000, 2_000_000_000)] {
            assert_eq!(
                rgba(track, &picture, width, height),
                Err(ProviderError::LimitExceeded(Limit::Memory)),
                "{width}x{height}"
            );
        }
    }

    #[test]
    fn the_poster_is_a_tenth_of_the_way_in_and_never_late() {
        assert_eq!(poster_time(None), 0);
        assert_eq!(poster_time(Some(0)), 0);
        assert_eq!(poster_time(Some(-5)), 0);
        assert_eq!(poster_time(Some(4_000_000)), 400_000);
        assert_eq!(poster_time(Some(3_600_000_000)), MAX_POSTER_US);
    }
}
