//! Reader policy for built-in still pages (PLAN §7).

use std::collections::BTreeSet;
use std::num::NonZeroU32;

use lt_format_api::Frame;

/// Still-image settings for a reader registry. Unset source limits retain
/// native size, subject to the host's unconditional decode budgets.
#[derive(Clone, Debug, Default)]
pub struct StillPolicy {
    added: BTreeSet<String>,
    excluded: BTreeSet<String>,
    /// Honour physical pixel aspect metadata during display.
    pub use_pixel_aspect: bool,
    /// Fit the loaded page within these dimensions when source limiting is enabled.
    pub maximum_source_size: Option<(NonZeroU32, NonZeroU32)>,
}

impl StillPolicy {
    /// Include an extension in book listings. Content must still pass probing.
    pub fn add_extension(&mut self, extension: &str) {
        self.added.insert(normalized(extension));
    }

    /// Exclude this extension even if a provider or addition lists it.
    pub fn exclude_extension(&mut self, extension: &str) {
        self.excluded.insert(normalized(extension));
    }

    pub(crate) fn added(&self, extension: &str) -> bool {
        !self.added.is_empty() && self.added.contains(&normalized(extension))
    }

    pub(crate) fn excluded(&self, extension: &str) -> bool {
        !self.excluded.is_empty() && self.excluded.contains(&normalized(extension))
    }
}

fn normalized(extension: &str) -> String {
    extension.trim_start_matches('.').to_ascii_lowercase()
}

pub(crate) fn fitted_size(
    (width, height): (u32, u32),
    maximum: (NonZeroU32, NonZeroU32),
) -> (u32, u32) {
    let (w, h) = (u64::from(width), u64::from(height));
    let (mw, mh) = (u64::from(maximum.0.get()), u64::from(maximum.1.get()));
    let (dw, dh) = if w <= mw && h <= mh {
        return (width, height);
    } else if mw * h <= mh * w {
        (mw, ((h * mw + w / 2) / w).max(1))
    } else {
        (((w * mh + h / 2) / h).max(1), mh)
    };
    (
        u32::try_from(dw).expect("within maximum width"),
        u32::try_from(dh).expect("within maximum height"),
    )
}

/// Shrink a validated full frame in place. Sampling pixel centres preserves
/// every channel and alpha convention without a second full-size allocation.
pub(crate) fn fit_frame(frame: &mut Frame, maximum: (NonZeroU32, NonZeroU32)) {
    let size = (frame.shape.width, frame.shape.height);
    let (width, height) = fitted_size(size, maximum);
    if (width, height) == size {
        return;
    }
    let (w, h) = (u64::from(size.0), u64::from(size.1));
    let (dw, dh) = (u64::from(width), u64::from(height));
    let channels = frame.shape.format.bytes_per_pixel();
    for y in 0..dh {
        let sy = (2 * y + 1) * h / (2 * dh);
        for x in 0..dw {
            let sx = (2 * x + 1) * w / (2 * dw);
            let src =
                usize::try_from((sy * w + sx) * u64::from(channels)).expect("validated frame");
            let dst = usize::try_from((y * dw + x) * u64::from(channels)).expect("fits source");
            frame.pixels.copy_within(src..src + channels as usize, dst);
        }
    }
    frame.shape.width = width;
    frame.shape.height = height;
    frame
        .pixels
        .truncate(usize::try_from(dw * dh * u64::from(channels)).expect("fits source"));
    frame.pixels.shrink_to_fit();
}
