//! Arithmetic the FFmpeg backend needs that does not touch FFmpeg: box
//! fitting, time conversion, audio trimming and chunking, and subtitle text.

/// FFmpeg's `AV_NOPTS_VALUE`.
pub const NO_PTS: i64 = i64::MIN;

/// The largest picture inside `max_w` by `max_h` that keeps the aspect of
/// `src_w` by `src_h`. A source that already fits is not enlarged.
#[must_use]
pub fn fit_box(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || (src_w <= max_w && src_h <= max_h) {
        return (src_w, src_h);
    }
    let scaled = |value: u32, num: u32, den: u32| -> u32 {
        let value = (u64::from(value) * u64::from(num) + u64::from(den) / 2) / u64::from(den);
        u32::try_from(value).unwrap_or(u32::MAX).max(1)
    };
    // Whether the width or the height limit binds, compared without dividing.
    if u64::from(max_w) * u64::from(src_h) <= u64::from(max_h) * u64::from(src_w) {
        (max_w.max(1), scaled(src_h, max_w, src_w).min(max_h.max(1)))
    } else {
        (scaled(src_w, max_h, src_h).min(max_w.max(1)), max_h.max(1))
    }
}

/// A timestamp in `num/den` second units as microseconds, rounded to
/// nearest. `None` for a missing timestamp, a time base with no positive
/// numerator or denominator, or a value that overflows.
#[must_use]
pub fn to_us(ts: i64, num: i32, den: i32) -> Option<i64> {
    if ts == NO_PTS || num <= 0 || den <= 0 {
        return None;
    }
    let scaled = i128::from(ts) * i128::from(num) * 1_000_000;
    let den = i128::from(den);
    let rounded = if scaled >= 0 {
        (scaled + den / 2) / den
    } else {
        (scaled - den / 2) / den
    };
    i64::try_from(rounded).ok()
}

/// Where a stream ends on the container's timeline, in microseconds, from its
/// start time and duration in `num/den` units. `None` when the container does
/// not say: a missing or non-positive duration, or an unusable time base. A
/// missing start time counts as zero.
#[must_use]
pub fn stream_end_us(start: i64, duration: i64, num: i32, den: i32) -> Option<i64> {
    if duration == NO_PTS || duration <= 0 {
        return None;
    }
    let start = if start == NO_PTS { 0 } else { start };
    to_us(start.checked_add(duration)?, num, den)
}

/// Where playback starts on the container's timeline, in microseconds. Audio
/// priming can put the container's start before zero, but only a picture that
/// starts there moves the playback clock. A missing start counts as zero.
#[must_use]
pub fn playback_start_us(container: i64, pictures: impl IntoIterator<Item = i64>) -> i64 {
    if container == NO_PTS {
        0
    } else if container < 0 {
        pictures.into_iter().fold(0, i64::min)
    } else {
        container
    }
}

/// A frame rate as thousandths of a frame per second; 0 when unknown.
#[must_use]
pub fn rate_milli(num: i32, den: i32) -> u32 {
    if num <= 0 || den <= 0 {
        return 0;
    }
    u32::try_from(i64::from(num) * 1000 / i64::from(den)).unwrap_or(0)
}

/// How many of the leading sample frames of a chunk that starts at
/// `chunk_start_us` fall before `target_us`, at `rate` frames per second.
#[must_use]
pub fn frames_before(target_us: i64, chunk_start_us: i64, rate: u32) -> u64 {
    let late = target_us.saturating_sub(chunk_start_us);
    if late <= 0 {
        return 0;
    }
    u64::try_from(late).unwrap_or(0) * u64::from(rate) / 1_000_000
}

/// Media time of the sample frame at `index` in a run that starts at
/// `start_us`.
#[must_use]
pub fn frame_time_us(start_us: i64, index: u64, rate: u32) -> i64 {
    let offset = index.saturating_mul(1_000_000) / u64::from(rate.max(1));
    start_us.saturating_add(i64::try_from(offset).unwrap_or(i64::MAX))
}

/// The largest chunk written to the ring: 20 ms of sample frames.
#[must_use]
pub fn chunk_frames(rate: u32) -> usize {
    usize::try_from(rate / 50).unwrap_or(1).max(1)
}

/// The text of an ASS dialogue event with its override tags and escapes
/// removed. A bare line passes through.
///
/// A decoder's ASS event is `ReadOrder,Layer,Style,Name,MarginL,MarginR,
/// MarginV,Effect,Text`; the text is everything after the eighth comma.
#[must_use]
pub fn plain_text(event: &str) -> String {
    // A script line starts with `Dialogue:` and has Start and End times as
    // well, which a decoder's packet event leaves out.
    let (body, fields) = match event.strip_prefix("Dialogue:") {
        Some(line) => (line.trim_start(), 10),
        None => (event, 9),
    };
    let text = body.splitn(fields, ',').nth(fields - 1).unwrap_or(body);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_tag = false;
    while let Some(c) = chars.next() {
        match c {
            '{' => in_tag = true,
            '}' if in_tag => in_tag = false,
            _ if in_tag => {}
            '\\' => match chars.peek() {
                Some('N' | 'n') => {
                    chars.next();
                    out.push('\n');
                }
                Some('h') => {
                    chars.next();
                    out.push(' ');
                }
                _ => out.push('\\'),
            },
            _ => out.push(c),
        }
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_ends_at_its_start_plus_its_duration_when_the_container_says() {
        assert_eq!(stream_end_us(0, 4_000, 1, 1000), Some(4_000_000));
        assert_eq!(stream_end_us(1_000, 4_000, 1, 1000), Some(5_000_000));
        assert_eq!(stream_end_us(NO_PTS, 4_000, 1, 1000), Some(4_000_000));
        assert_eq!(stream_end_us(0, NO_PTS, 1, 1000), None);
        assert_eq!(stream_end_us(0, 0, 1, 1000), None);
        assert_eq!(stream_end_us(0, 4_000, 1, 0), None);
        assert_eq!(stream_end_us(i64::MAX, 1, 1, 1000), None);
    }

    #[test]
    fn audio_priming_does_not_move_the_playback_start_but_an_early_picture_does() {
        assert_eq!(playback_start_us(-21_333, [0]), 0);
        assert_eq!(playback_start_us(-2_000_000, [-2_000_000]), -2_000_000);
        assert_eq!(playback_start_us(-2_021_333, [0, -2_000_000]), -2_000_000);
        assert_eq!(playback_start_us(-6_500, []), 0);
        assert_eq!(playback_start_us(1_400_000, [1_480_000]), 1_400_000);
        assert_eq!(playback_start_us(NO_PTS, []), 0);
    }

    #[test]
    fn boxes_shrink_to_fit_and_keep_aspect_but_never_grow() {
        assert_eq!(fit_box(1280, 720, 640, 640), (640, 360));
        assert_eq!(fit_box(1280, 720, 320, 180), (320, 180));
        assert_eq!(fit_box(1280, 720, 1920, 1080), (1280, 720));
        assert_eq!(fit_box(3840, 2160, 1920, 1080), (1920, 1080));
        assert_eq!(fit_box(720, 1280, 640, 640), (360, 640));
        assert_eq!(fit_box(1000, 1, 10, 10), (10, 1));
        assert_eq!(fit_box(1, 1000, 10, 10), (1, 10));
        assert_eq!(fit_box(0, 5, 10, 10), (0, 5));
    }

    #[test]
    fn a_fitted_box_never_exceeds_its_limits() {
        for (w, h, mw, mh) in [
            (1921, 1081, 640, 360),
            (4096, 1717, 1000, 1000),
            (7, 3, 5, 5),
        ] {
            let (fw, fh) = fit_box(w, h, mw, mh);
            assert!(fw <= mw && fh <= mh && fw >= 1 && fh >= 1, "{fw}x{fh}");
        }
    }

    #[test]
    fn timestamps_convert_with_rounding_and_refuse_missing_ones() {
        assert_eq!(to_us(1, 1, 30), Some(33_333));
        assert_eq!(to_us(3, 1, 90_000), Some(33));
        assert_eq!(to_us(-3, 1, 90_000), Some(-33));
        assert_eq!(to_us(0, 1, 1000), Some(0));
        assert_eq!(to_us(NO_PTS, 1, 1000), None);
        assert_eq!(to_us(5, 1, 0), None);
        assert_eq!(to_us(5, 0, 1000), None);
        assert_eq!(to_us(i64::MAX, 1000, 1), None);
    }

    #[test]
    fn frame_rates_become_thousandths() {
        assert_eq!(rate_milli(30, 1), 30_000);
        assert_eq!(rate_milli(30_000, 1001), 29_970);
        assert_eq!(rate_milli(0, 1), 0);
        assert_eq!(rate_milli(30, 0), 0);
    }

    #[test]
    fn audio_trims_to_the_target_and_times_its_chunks() {
        assert_eq!(frames_before(1_000_000, 990_000, 48_000), 480);
        assert_eq!(frames_before(1_000_000, 1_000_000, 48_000), 0);
        assert_eq!(frames_before(1_000_000, 1_500_000, 48_000), 0);
        assert_eq!(frame_time_us(1_000_000, 480, 48_000), 1_010_000);
        assert_eq!(frame_time_us(0, 48_000, 48_000), 1_000_000);
        assert_eq!(chunk_frames(48_000), 960);
        assert_eq!(chunk_frames(8_000), 160);
        assert_eq!(chunk_frames(10), 1);
    }

    #[test]
    fn ass_events_lose_their_markup() {
        assert_eq!(plain_text("0,0,Default,,0,0,0,,second 3"), "second 3");
        assert_eq!(
            plain_text(
                "Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\i1}Hello{\\i0}\\Nthere\\hfriend"
            ),
            "Hello\nthere friend"
        );
        assert_eq!(plain_text("plain line"), "plain line");
        assert_eq!(plain_text("1,0,x,,0,0,0,,a, b, c"), "a, b, c");
        assert_eq!(plain_text("0,0,Default,,0,0,0,,{\\an8}"), "");
        assert_eq!(plain_text("0,0,Default,,0,0,0,,back\\slash"), "back\\slash");
    }
}
