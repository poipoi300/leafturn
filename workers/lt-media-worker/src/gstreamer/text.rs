//! The pure decisions of the GStreamer backend: picture fitting, seek
//! alignment, subtitle text, element ranks and error mapping.

use lt_format_api::ProviderError;

/// Plugins whose decoders use a GPU or a fixed-function block. The CPU path
/// is the baseline everywhere (PLAN §6.5); hardware decode belongs to the
/// first-party decode service, so the backend keeps these out of
/// autoplugging.
const HARDWARE_PLUGINS: &[&str] = &[
    "nvcodec",
    "va",
    "vaapi",
    "vulkan",
    "v4l2codecs",
    "v4l2",
    "amfcodec",
    "msdk",
    "qsv",
    "d3d11",
    "d3d12",
    "applemedia",
    "androidmedia",
];

/// Whether decoders of the plugin named `plugin` run on hardware.
#[must_use]
pub fn is_hardware_plugin(plugin: &str) -> bool {
    HARDWARE_PLUGINS.contains(&plugin)
}

/// The size to scale a picture to: its display size (pixel aspect applied)
/// fitted inside `max_w` by `max_h`, keeping aspect and never enlarged.
///
/// Returns at least one pixel in each direction.
#[must_use]
pub fn fit_box(width: u32, height: u32, par: (u32, u32), max_w: u32, max_h: u32) -> (u32, u32) {
    let (par_n, par_d) = (u64::from(par.0.max(1)), u64::from(par.1.max(1)));
    // Work in units of 1/par_d pixel so the pixel aspect stays exact.
    let display_w = u64::from(width) * par_n;
    let display_h = u64::from(height) * par_d;
    let (limit_w, limit_h) = (u64::from(max_w) * par_d, u64::from(max_h) * par_d);
    // The scale is `num / den`, capped at 1.
    let (mut num, mut den) = (1_u64, 1_u64);
    for (limit, extent) in [(limit_w, display_w), (limit_h, display_h)] {
        if extent > 0 && limit * den < extent * num {
            (num, den) = (limit, extent);
        }
    }
    let scaled = |extent: u64, unit: u64| {
        let denominator = den * unit;
        u32::try_from((extent * num + denominator / 2) / denominator).unwrap_or(u32::MAX)
    };
    (
        scaled(display_w, par_d).max(1),
        scaled(u64::from(height), 1).max(1),
    )
}

/// Skips to just after `close` in `chars`, if it occurs.
fn skip_to(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, close: char) {
    for skipped in chars.by_ref() {
        if skipped == close {
            break;
        }
    }
}

/// Reads an entity name after `&`, up to the `;` that closes it. Returns the
/// name and whether it was closed; stops early at anything that cannot be
/// part of an entity, leaving that character unread.
fn read_entity(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> (String, bool) {
    let mut entity = String::new();
    while let Some(&next) = chars.peek() {
        if next == ';' {
            chars.next();
            return (entity, true);
        }
        if next == '&' || entity.len() >= 6 || next.is_whitespace() {
            break;
        }
        entity.push(next);
        chars.next();
    }
    (entity, false)
}

/// Plain text of a subtitle cue.
///
/// Removes pango and HTML-style tags, ASS override blocks (`{...}`), and
/// decodes the few entities pango markup uses; ASS line breaks become
/// newlines. Whitespace around the result is trimmed.
#[must_use]
pub fn strip_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' => skip_to(&mut chars, '>'),
            '{' => skip_to(&mut chars, '}'),
            '\\' if matches!(chars.peek(), Some('N' | 'n')) => {
                chars.next();
                out.push('\n');
            }
            '&' => {
                let (entity, closed) = read_entity(&mut chars);
                match (closed, entity.as_str()) {
                    (true, "amp") => out.push('&'),
                    (true, "lt") => out.push('<'),
                    (true, "gt") => out.push('>'),
                    (true, "quot") => out.push('"'),
                    (true, "apos") => out.push('\''),
                    _ => {
                        out.push('&');
                        out.push_str(&entity);
                        if closed {
                            out.push(';');
                        }
                    }
                }
            }
            other => out.push(other),
        }
    }
    out.trim().to_owned()
}

/// What went wrong, as GStreamer's error domains say it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// No element recognised the stream (`StreamError::TypeNotFound`).
    TypeNotFound,
    /// A stream's codec has no decoder (`StreamError::CodecNotFound`).
    CodecNotFound,
    /// The container or a stream is damaged (demux, decode or format errors).
    Damaged,
    /// The source ended or could not be read.
    Truncated,
    /// Anything else.
    Other,
}

/// The typed error for a pipeline failure with `text` as GStreamer's message.
#[must_use]
pub fn provider_error(failure: Failure, text: &str) -> ProviderError {
    match failure {
        Failure::TypeNotFound => ProviderError::Unsupported,
        Failure::CodecNotFound => ProviderError::DependencyMissing(text.to_owned()),
        Failure::Damaged | Failure::Other => ProviderError::Corrupt(text.to_owned()),
        Failure::Truncated => ProviderError::Truncated,
    }
}

/// Splits `frames` sample frames into chunks of at most `max` frames:
/// `(first_frame, frames)` pairs.
pub fn chunks(frames: usize, max: usize) -> impl Iterator<Item = (usize, usize)> {
    let max = max.max(1);
    (0..frames)
        .step_by(max)
        .map(move |first| (first, max.min(frames - first)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_shrink_to_the_box_and_never_grow() {
        assert_eq!(fit_box(1280, 720, (1, 1), 640, 640), (640, 360));
        assert_eq!(fit_box(1280, 720, (1, 1), 1920, 1080), (1280, 720));
        assert_eq!(fit_box(1280, 720, (1, 1), 320, 180), (320, 180));
        assert_eq!(fit_box(3840, 2160, (1, 1), 1920, 1080), (1920, 1080));
        assert_eq!(fit_box(720, 480, (1, 1), 4000, 4000), (720, 480));
        // Tall pictures are limited by the height.
        assert_eq!(fit_box(720, 1280, (1, 1), 640, 640), (360, 640));
    }

    #[test]
    fn pixel_aspect_changes_the_display_size() {
        // 720x576 PAL widescreen: pixels are 64:45 wide.
        assert_eq!(fit_box(720, 576, (64, 45), 4000, 4000), (1024, 576));
        assert_eq!(fit_box(720, 576, (64, 45), 512, 512), (512, 288));
        // A zero aspect is read as square.
        assert_eq!(fit_box(100, 50, (0, 0), 100, 100), (100, 50));
    }

    #[test]
    fn degenerate_boxes_still_give_a_picture() {
        assert_eq!(fit_box(1920, 1080, (1, 1), 1, 1), (1, 1));
        assert_eq!(fit_box(0, 0, (1, 1), 100, 100), (1, 1));
        assert_eq!(fit_box(u32::MAX, 10, (1, 1), 100, 100), (100, 1));
    }

    #[test]
    fn markup_is_removed_and_entities_decoded() {
        assert_eq!(strip_markup("second 3"), "second 3");
        assert_eq!(strip_markup("<b>bold</b> <i>it</i>"), "bold it");
        assert_eq!(strip_markup("{\\an8}top{\\b1}"), "top");
        assert_eq!(strip_markup("a\\Nb\\nc"), "a\nb\nc");
        assert_eq!(
            strip_markup("Tom &amp; Jerry &lt;3 &quot;hi&quot; &apos;x&apos; &gt;"),
            "Tom & Jerry <3 \"hi\" 'x' >"
        );
        assert_eq!(strip_markup("  padded \n"), "padded");
        assert_eq!(strip_markup("日本語 <span>字幕</span>"), "日本語 字幕");
    }

    #[test]
    fn stray_ampersands_and_unclosed_markup_do_not_lose_text() {
        assert_eq!(strip_markup("fish & chips"), "fish & chips");
        assert_eq!(strip_markup("a &unknown; b"), "a &unknown; b");
        assert_eq!(strip_markup("a &toolongentity b"), "a &toolongentity b");
        assert_eq!(strip_markup("5 < 6"), "5");
        assert_eq!(strip_markup("{unclosed"), "");
        assert_eq!(strip_markup("trailing \\"), "trailing \\");
        assert_eq!(strip_markup("&&amp;"), "&&");
    }

    #[test]
    fn hardware_decoder_plugins_are_recognised_by_name() {
        for plugin in [
            "nvcodec",
            "va",
            "vulkan",
            "v4l2codecs",
            "d3d11",
            "applemedia",
        ] {
            assert!(is_hardware_plugin(plugin), "{plugin}");
        }
        for plugin in ["libav", "openh264", "videoparsersbad", "coreelements"] {
            assert!(!is_hardware_plugin(plugin), "{plugin}");
        }
    }

    #[test]
    fn failures_map_to_the_typed_errors_the_host_acts_on() {
        assert_eq!(
            provider_error(Failure::TypeNotFound, "x"),
            ProviderError::Unsupported
        );
        assert_eq!(
            provider_error(Failure::CodecNotFound, "no decoder for h265"),
            ProviderError::DependencyMissing("no decoder for h265".into())
        );
        assert_eq!(
            provider_error(Failure::Damaged, "bad"),
            ProviderError::Corrupt("bad".into())
        );
        assert_eq!(
            provider_error(Failure::Other, "odd"),
            ProviderError::Corrupt("odd".into())
        );
        assert_eq!(
            provider_error(Failure::Truncated, "eof"),
            ProviderError::Truncated
        );
    }

    #[test]
    fn sample_frames_split_into_bounded_chunks() {
        assert_eq!(
            chunks(10, 4).collect::<Vec<_>>(),
            vec![(0, 4), (4, 4), (8, 2)]
        );
        assert_eq!(chunks(4, 4).collect::<Vec<_>>(), vec![(0, 4)]);
        assert_eq!(chunks(0, 4).count(), 0);
        assert_eq!(
            chunks(3, 0).collect::<Vec<_>>(),
            vec![(0, 1), (1, 1), (2, 1)]
        );
    }
}
