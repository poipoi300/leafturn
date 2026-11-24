//! How a transient message is presented.

/// How a message is shown, as NeeView 46.3's `ShowMessageStyle` names it.
///
/// The variants and their order are upstream's. `Normal` is the default of
/// every `NoticeConfig` style, including `NowLoadingShowMessageStyle`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShowMessageStyle {
    /// Show nothing.
    None,
    /// A label and icon in the middle of the view.
    #[default]
    Normal,
    /// The icon alone in the middle of the view.
    NormalIconOnly,
    /// A small label and icon in the corner.
    Tiny,
    /// The icon alone in the corner.
    TinyIconOnly,
}

impl ShowMessageStyle {
    /// Whether the message is shown at all.
    #[must_use]
    pub const fn is_shown(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Whether the message sits in the corner rather than the middle.
    #[must_use]
    pub const fn is_tiny(self) -> bool {
        matches!(self, Self::Tiny | Self::TinyIconOnly)
    }

    /// Whether the message has its words, not just its icon.
    #[must_use]
    pub const fn has_text(self) -> bool {
        matches!(self, Self::Normal | Self::Tiny)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_style_is_upstreams_normal() {
        assert_eq!(ShowMessageStyle::default(), ShowMessageStyle::Normal);
    }

    #[test]
    fn styles_say_where_and_whether_they_speak() {
        use ShowMessageStyle::{None, Normal, NormalIconOnly, Tiny, TinyIconOnly};
        let styles = [None, Normal, NormalIconOnly, Tiny, TinyIconOnly];
        assert_eq!(
            styles.map(ShowMessageStyle::is_shown),
            [false, true, true, true, true]
        );
        assert_eq!(
            styles.map(ShowMessageStyle::is_tiny),
            [false, false, false, true, true]
        );
        assert_eq!(
            styles.map(ShowMessageStyle::has_text),
            [false, true, false, true, false]
        );
    }
}
