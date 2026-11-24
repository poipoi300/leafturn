/// The theme a reader follows, persisted as NeeView 46.3's `Theme.ThemeType`.
///
/// Leafturn offers three of NeeView's members under their upstream spellings
/// and keeps its default. NeeView's monochrome, high-contrast and custom
/// themes have no Leafturn counterpart yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThemeType {
    /// Follow the OS light or dark appearance as it changes.
    System,
    /// The built-in light theme.
    Light,
    /// The built-in dark theme.
    #[default]
    Dark,
}
