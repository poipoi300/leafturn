//! Reader theme selection and publication.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use async_channel::{Receiver, Sender};
use gpui_kit::{
    AnyView, App, AppContext as _, ClickEvent, Context, CursorStyle, Div, FocusHandle, FontWeight,
    Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, Role,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Task, Toggled, Window,
    WindowAppearance, div, px, rgba, svg,
};
use lt_command::{Argument, Background, CommandId, Invocation};
use lt_theme::{BackgroundMode, ColorToken, ReaderTheme, ThemeSet, ThemeType};
use notify::{Event, EventKind, RecursiveMode, Watcher as _};

use super::ReaderView;

/// Ink opacities for chrome painted on the surface. The `chrome_contrast` test
/// holds every built-in theme's text and indicator pairs to WCAG with these.
pub(super) mod alpha {
    /// Decorative dividers and resting button outlines.
    pub const RULE: f32 = 0.22;
    /// Decorative outline of the theme diagnostic.
    pub const DIAGNOSTIC_BORDER: f32 = 0.48;
    /// Outline of a hovered button.
    pub const HOVER_BORDER: f32 = 0.65;
    /// Fill of the open Pages button. Too faint to mark a state alone, so the
    /// button is also underlined. Page list rows use the theme's `list.*` tokens.
    pub const SELECTED_FILL: f32 = 0.16;
    /// Secondary text, such as page numbers.
    pub const MUTED_TEXT: f32 = 0.76;
}

/// Initial theme for a reader window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ThemeSource {
    /// The light or dark built-in that matches the OS appearance, following
    /// its changes.
    System,
    /// Soft neutral light built-in.
    Light,
    /// Neutral slate dark built-in.
    #[default]
    Dark,
    /// The first variant in a watched Kit theme set.
    File(PathBuf),
    /// Black and white, with motion disabled.
    Safe,
}

impl From<ThemeType> for ThemeSource {
    fn from(theme: ThemeType) -> Self {
        match theme {
            ThemeType::System => Self::System,
            ThemeType::Light => Self::Light,
            ThemeType::Dark => Self::Dark,
        }
    }
}

/// The reader's user chose a persistable theme from the toolbar or with `T`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeTypeChanged(pub ThemeType);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    System,
    Light,
    Dark,
    File,
    Safe,
}

impl Choice {
    /// The `Theme.ThemeType` this choice persists as, if any.
    fn theme_type(self) -> Option<ThemeType> {
        match self {
            Self::System => Some(ThemeType::System),
            Self::Light => Some(ThemeType::Light),
            Self::Dark => Some(ThemeType::Dark),
            Self::File | Self::Safe => None,
        }
    }

    /// The accessible name, which is also the start of the tooltip.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::System => "System theme",
            Self::Light => "Light theme",
            Self::Dark => "Dark theme",
            Self::File => "Theme file",
            Self::Safe => "Safe theme",
        }
    }
}

/// The toolbar's theme choices in `T` order. File appears with a theme file.
const SEGMENTS: [(Choice, &[u8]); 4] = [
    (
        Choice::System,
        include_bytes!("../../data/icons/system.svg"),
    ),
    (Choice::Light, include_bytes!("../../data/icons/light.svg")),
    (Choice::Dark, include_bytes!("../../data/icons/dark.svg")),
    (Choice::File, include_bytes!("../../data/icons/file.svg")),
];

static BUILT_INS: LazyLock<ThemeSet> = LazyLock::new(|| {
    ThemeSet::load(include_bytes!("../../data/reader-themes.json"))
        .expect("bundled reader themes are validated")
});

fn built_in(choice: Choice, os_dark: bool) -> Option<ReaderTheme> {
    let index = match choice {
        Choice::Light => 0,
        Choice::Dark => 1,
        Choice::System => usize::from(os_dark),
        Choice::Safe => 2,
        Choice::File => return None,
    };
    Some(BUILT_INS.variants()[index].clone())
}

/// The built-in theme a `Theme.ThemeType` paints under the OS appearance.
pub(super) fn built_in_theme(theme: ThemeType, os_dark: bool) -> ReaderTheme {
    let choice = match theme {
        ThemeType::System => Choice::System,
        ThemeType::Light => Choice::Light,
        ThemeType::Dark => Choice::Dark,
    };
    built_in(choice, os_dark).expect("theme types are bundled")
}

pub(super) fn is_dark(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

#[derive(Clone, Copy)]
enum Canvas {
    Themed,
    Background(Background),
}

struct Button {
    canvas: Canvas,
    label: &'static str,
    focus: FocusHandle,
}

pub(super) struct Appearance {
    pub theme: ReaderTheme,
    pub background: BackgroundMode,
    pub diagnostic: Option<String>,
    pub choice: Choice,
    /// Whether the OS currently prefers a dark appearance.
    os_dark: bool,
    file: Option<PathBuf>,
    watch: Option<Task<()>>,
    theme_focus: [FocusHandle; 4],
    canvas_buttons: [Button; 3],
}

impl Appearance {
    pub fn new(window: &Window, cx: &mut Context<ReaderView>) -> Self {
        let focus = || cx.focus_handle().tab_stop(true);
        let theme_focus = [focus(), focus(), focus(), focus()];
        let button = |label, canvas| Button {
            canvas,
            label,
            focus: focus(),
        };
        let canvas_buttons = [
            button("Match theme", Canvas::Themed),
            button("Black", Canvas::Background(Background::Black)),
            button("White", Canvas::Background(Background::White)),
        ];
        Self {
            theme: built_in(Choice::Dark, false).expect("dark is bundled"),
            background: BackgroundMode::Themed,
            diagnostic: None,
            choice: Choice::Dark,
            os_dark: is_dark(window.appearance()),
            file: None,
            watch: None,
            theme_focus,
            canvas_buttons,
        }
    }

    pub fn set_source(
        &mut self,
        source: ThemeSource,
        window: &mut Window,
        cx: &mut Context<ReaderView>,
    ) {
        let choice = match source {
            ThemeSource::System => Choice::System,
            ThemeSource::Light => Choice::Light,
            ThemeSource::Dark => Choice::Dark,
            ThemeSource::Safe => Choice::Safe,
            ThemeSource::File(path) => {
                self.file = Some(path);
                Choice::File
            }
        };
        self.select(choice, window, cx);
    }

    /// The source that reopens the current choice, as when a book is replaced.
    pub fn source(&self) -> ThemeSource {
        match self.choice {
            Choice::System => ThemeSource::System,
            Choice::Light => ThemeSource::Light,
            Choice::Dark => ThemeSource::Dark,
            Choice::Safe => ThemeSource::Safe,
            Choice::File => ThemeSource::File(self.file.clone().expect("File has a theme file")),
        }
    }

    /// The watched theme file `T` can return to, whichever choice is active.
    pub fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    /// Offers a theme file in the toggle without selecting it.
    pub fn attach_file(&mut self, path: PathBuf, cx: &mut Context<ReaderView>) {
        self.file = Some(path);
        cx.notify();
    }

    /// Moves to the next toolbar choice, as `T` does. Safe mode starts over.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<ReaderView>) {
        let next = match self.choice {
            Choice::System => Choice::Light,
            Choice::Light => Choice::Dark,
            Choice::Dark if self.file.is_some() => Choice::File,
            Choice::Dark | Choice::File | Choice::Safe => Choice::System,
        };
        self.choose(next, window, cx);
    }

    /// Applies a user's choice and reports a new persistable one.
    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<ReaderView>) {
        if choice == self.choice {
            return;
        }
        self.select(choice, window, cx);
        if let Some(theme) = choice.theme_type() {
            cx.emit(ThemeTypeChanged(theme));
            super::settings::remember("Theme.ThemeType", |settings| settings.theme = theme, cx);
        }
    }

    /// Follows a `Theme.ThemeType` edit from the settings, leaving a session
    /// theme such as safe mode for it.
    pub fn apply_theme_type(
        &mut self,
        theme: ThemeType,
        window: &mut Window,
        cx: &mut Context<ReaderView>,
    ) {
        let choice = match theme {
            ThemeType::System => Choice::System,
            ThemeType::Light => Choice::Light,
            ThemeType::Dark => Choice::Dark,
        };
        if choice != self.choice {
            self.select(choice, window, cx);
        }
    }

    /// Records the OS appearance and restyles a reader that follows it.
    pub fn follow_os(&mut self, appearance: WindowAppearance, cx: &mut Context<ReaderView>) {
        if is_dark(appearance) == self.os_dark {
            return;
        }
        self.os_dark = !self.os_dark;
        if self.choice == Choice::System {
            self.theme = built_in(Choice::System, self.os_dark).expect("system is bundled");
        }
        // The System tooltip names the OS appearance under any choice.
        cx.notify();
    }

    fn select(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<ReaderView>) {
        self.watch = None;
        self.choice = choice;
        self.diagnostic = None;
        if let Some(theme) = built_in(choice, self.os_dark) {
            self.theme = theme;
            if choice == Choice::Safe {
                self.background = BackgroundMode::Themed;
            }
        } else if let Some(path) = self.file.clone() {
            let (updates, results) = async_channel::bounded(1);
            self.watch = Some(cx.spawn_in(window, async move |reader, cx| {
                let _watch = cx.background_spawn(watch_file(path, updates));
                while let Ok(result) = results.recv().await {
                    if reader
                        .update_in(cx, |reader, _, cx| {
                            reader.appearance.publish(result);
                            cx.notify();
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            }));
        }
        cx.notify();
    }

    fn publish(&mut self, update: Result<ReaderTheme, String>) {
        match update {
            Ok(theme) => {
                self.theme = theme;
                self.diagnostic = None;
            }
            Err(error) => self.diagnostic = Some(error),
        }
    }

    pub fn run_background_command(&mut self, command: Invocation) -> bool {
        let (CommandId::SetBackground, Some(Argument::Background(color))) =
            (command.id(), command.argument())
        else {
            return false;
        };
        self.background = canvas_mode(color);
        true
    }

    pub fn foreground(&self) -> Hsla {
        paint(self.theme.color(ColorToken::OsdForeground))
    }

    pub fn surface(&self) -> Hsla {
        paint(self.theme.osd_background(self.background))
    }

    pub fn toolbar(
        &self,
        title: &str,
        progress: &str,
        width: Pixels,
        cx: &Context<ReaderView>,
    ) -> Div {
        let ink = self.foreground();
        let compact = compact(width);
        // Safe mode checks no theme, so the wide toolbar names it instead.
        let safe = self.choice == Choice::Safe;
        let mut theme = if safe {
            group("theme-controls", Choice::Safe.name(), !compact)
        } else {
            group("theme-controls", "Theme", false)
        };
        let mut track = div()
            .flex()
            .items_center()
            .p(px(1.0))
            .rounded_lg()
            .border_1()
            .border_color(ink.opacity(alpha::RULE));
        for (index, (choice, _)) in SEGMENTS.iter().enumerate() {
            if *choice != Choice::File || self.file.is_some() {
                track = track.child(self.segment(index, cx));
            }
        }
        theme = theme.child(track);
        let mut canvas = group("canvas-controls", "Canvas", !compact)
            .border_l_1()
            .border_color(ink.opacity(alpha::RULE))
            .pl_4();
        if compact {
            canvas = canvas.pl_2();
        }
        for button in &self.canvas_buttons {
            canvas = canvas.child(button.render(self, ink, compact, cx));
        }
        let toolbar = div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(super::TOOLBAR_HEIGHT))
            .bg(self.surface())
            .border_b_1()
            .border_color(ink.opacity(alpha::RULE))
            .flex()
            .items_center()
            .gap_4()
            .px_5()
            .text_size(px(13.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title.to_owned()),
                    )
                    .child(div().flex_shrink_0().child(progress.to_owned())),
            )
            .child(theme)
            .child(canvas);
        if compact {
            toolbar.gap_1p5().px_2()
        } else {
            toolbar
        }
    }

    /// The themed tooltip view for a theme choice.
    pub(super) fn tip(&self, choice: Choice) -> Tip {
        Tip {
            text: self.tooltip(choice).into(),
            ink: self.foreground(),
            surface: self.surface(),
        }
    }

    /// The tooltip text for a theme choice.
    pub(super) fn tooltip(&self, choice: Choice) -> String {
        match (choice, &self.file) {
            (Choice::System, _) => {
                let now = if self.os_dark { "dark" } else { "light" };
                format!("System theme · Follows the OS, now {now}")
            }
            (Choice::File, Some(path)) => {
                let name = path.file_name().unwrap_or(path.as_os_str());
                format!("Theme file · {}", name.to_string_lossy())
            }
            _ => choice.name().to_owned(),
        }
    }

    /// One icon of the theme toggle. A checked choice is an ink tile with a
    /// surface icon; focus and hover draw a ring one pixel outside the tile.
    pub(super) fn segment(&self, index: usize, cx: &Context<ReaderView>) -> Stateful<Div> {
        let (choice, icon) = SEGMENTS[index];
        let checked = self.choice == choice;
        let ink = self.foreground();
        let surface = self.surface();
        let tip = self.tip(choice);
        let segment = div()
            .id(choice.name())
            .track_focus(&self.theme_focus[index])
            .role(Role::Button)
            .aria_label(choice.name())
            .aria_toggled(if checked {
                Toggled::True
            } else {
                Toggled::False
            })
            .tooltip(tooltip(tip))
            .cursor(CursorStyle::PointingHand)
            .size(px(30.0))
            .p(px(1.0))
            .rounded(px(7.0))
            .border_2()
            .border_color(ink.opacity(0.0))
            .hover(move |style| style.border_color(ink.opacity(alpha::HOVER_BORDER)))
            .focus_visible(move |style| style.border_color(ink))
            .on_click(cx.listener(move |reader, _: &ClickEvent, window, cx| {
                reader.appearance.choose(choice, window, cx);
            }))
            .child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.0))
                    .bg(ink.opacity(if checked { 1.0 } else { 0.0 }))
                    .child(svg().data(icon).size(px(16.0)).text_color(if checked {
                        surface
                    } else {
                        ink
                    })),
            );
        if choice == Choice::System {
            segment.aria_description("Follows the OS light or dark appearance")
        } else {
            segment
        }
    }
}

/// Builds a tooltip view for GPUI to show on hover.
pub(super) fn tooltip(tip: Tip) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |_, cx| cx.new(|_| tip.clone()).into()
}

#[derive(Clone)]
pub(super) struct Tip {
    pub(super) text: SharedString,
    ink: Hsla,
    surface: Hsla,
}

impl Tip {
    /// A tooltip in the colours of the reader's chrome.
    pub(super) fn new(text: impl Into<SharedString>, appearance: &Appearance) -> Self {
        Self {
            text: text.into(),
            ink: appearance.foreground(),
            surface: appearance.surface(),
        }
    }
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .mt_1()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(self.ink.opacity(alpha::RULE))
            .bg(self.surface)
            .shadow_md()
            .text_color(self.ink)
            .text_size(px(12.0))
            .child(self.text.clone())
    }
}

/// A resolved straight-alpha sRGB token as a GPUI colour.
pub(super) fn paint(color: [u8; 4]) -> Hsla {
    rgba(u32::from_be_bytes(color)).into()
}

fn canvas_mode(color: Background) -> BackgroundMode {
    match color {
        Background::Black => BackgroundMode::Black,
        Background::White => BackgroundMode::White,
    }
}

/// Whether the toolbar drops its headings and tightens its spacing. The full
/// toolbar must fit the File icon, Safe theme heading and Filename order, and
/// the compact one the same controls at the 570 px minimum window width.
pub(super) fn compact(width: Pixels) -> bool {
    width < px(800.0)
}

/// Inline padding of a toolbar text button.
pub(super) fn button_padding(compact: bool) -> Pixels {
    px(if compact { 6.0 } else { 8.0 })
}

fn group(id: &'static str, label: &'static str, show_heading: bool) -> Stateful<Div> {
    let group = div()
        .id(id)
        .role(Role::Group)
        .aria_label(label)
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap_1();
    if show_heading {
        group.child(div().mr_1().font_weight(FontWeight::MEDIUM).child(label))
    } else {
        group
    }
}

impl Button {
    fn render(
        &self,
        appearance: &Appearance,
        ink: Hsla,
        compact: bool,
        cx: &Context<ReaderView>,
    ) -> impl IntoElement {
        let canvas = self.canvas;
        let (selected, label) = match canvas {
            Canvas::Themed => (
                appearance.background == BackgroundMode::Themed,
                "Match the canvas to the theme".to_owned(),
            ),
            Canvas::Background(color) => (
                appearance.background == canvas_mode(color),
                format!("{} canvas", self.label),
            ),
        };
        div()
            .id(self.label)
            .track_focus(&self.focus)
            .role(Role::Button)
            .aria_label(label)
            .aria_toggled(if selected {
                Toggled::True
            } else {
                Toggled::False
            })
            .cursor(CursorStyle::PointingHand)
            .px(button_padding(compact))
            .h_8()
            .flex()
            .items_center()
            .rounded_md()
            .border_2()
            .border_color(ink.opacity(0.0))
            .hover(move |style| style.border_color(ink.opacity(alpha::HOVER_BORDER)))
            .focus_visible(move |style| style.border_color(ink))
            .on_click(
                cx.listener(move |reader, _: &ClickEvent, _, cx| match canvas {
                    Canvas::Themed => {
                        reader.appearance.background = BackgroundMode::Themed;
                        super::settings::remember(
                            "Background.BackgroundType",
                            |settings| settings.background = BackgroundMode::Themed,
                            cx,
                        );
                        cx.notify();
                    }
                    Canvas::Background(color) => {
                        let command = CommandId::SetBackground
                            .spec()
                            .invocation(Some(Argument::Background(color)))
                            .expect("registered canvas argument");
                        reader.dispatch_background(command, cx);
                    }
                }),
            )
            .child(
                div()
                    .border_b_1()
                    .border_color(ink.opacity(if selected { 1.0 } else { 0.0 }))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .child(self.label),
            )
    }
}

#[cfg(test)]
impl Appearance {
    /// The focus handle of a theme toggle choice.
    pub(super) fn theme_focus(&self, choice: Choice) -> &FocusHandle {
        let index = SEGMENTS
            .iter()
            .position(|(segment, _)| *segment == choice)
            .expect("a toolbar choice");
        &self.theme_focus[index]
    }
}

async fn watch_file(path: PathBuf, updates: Sender<Result<ReaderTheme, String>>) {
    let (events, changes) = async_channel::bounded(1);
    let watched = (|| {
        let name = path.file_name().ok_or("expected a theme file path")?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let directory = fs::canonicalize(parent).map_err(|e| e.to_string())?;
        let absolute = directory.join(name);
        let selected = absolute.clone();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            if event.as_ref().is_err()
                || event.as_ref().is_ok_and(|event| affects(event, &selected))
            {
                let _ = events.try_send(event.map(|_| ()));
            }
        })
        .map_err(|e| e.to_string())?;
        // Editors can replace the file and its inode on each save.
        watcher
            .watch(&directory, RecursiveMode::NonRecursive)
            .map_err(|e| e.to_string())?;
        Ok::<_, String>((absolute, watcher))
    })();
    let (absolute, _watcher) = match watched {
        Ok(watched) => watched,
        Err(error) => {
            let _ = updates
                .send(Err(format!("Cannot watch {}: {error}", path.display())))
                .await;
            return;
        }
    };
    send_updates(&absolute, &path, changes, updates).await;
}

fn affects(event: &Event, path: &Path) -> bool {
    event.need_rescan()
        || (matches!(
            event.kind,
            EventKind::Any | EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
        ) && event.paths.iter().any(|changed| changed == path))
}

async fn send_updates(
    absolute: &Path,
    display_path: &Path,
    changes: Receiver<notify::Result<()>>,
    updates: Sender<Result<ReaderTheme, String>>,
) {
    let mut change: notify::Result<()> = Ok(());
    loop {
        let result = change
            .map_err(|error| error.to_string())
            .and_then(|()| fs::read(absolute).map_err(|error| error.to_string()))
            .and_then(|bytes| ThemeSet::load(&bytes).map(|set| set.variants()[0].clone()))
            .map_err(|error| format!("Theme {}: {error}", display_path.display()));
        if updates.send(result).await.is_err() {
            return;
        }
        let Ok(next) = changes.recv().await else {
            return;
        };
        change = next;
    }
}

#[cfg(test)]
pub(super) mod chrome_contrast {
    use lt_theme::{BackgroundMode, ColorToken, ReaderTheme};

    use super::{Choice, alpha, built_in};

    /// Every built-in theme, including safe mode.
    pub(in crate::reader) const BUILT_INS: [(&str, Choice); 3] = [
        ("Light", Choice::Light),
        ("Dark", Choice::Dark),
        ("Safe", Choice::Safe),
    ];

    pub(in crate::reader) fn theme(choice: Choice) -> ReaderTheme {
        built_in(choice, false).expect("bundled theme")
    }

    /// Source-over in gamma sRGB, as the GPU paints these layers.
    pub(in crate::reader) fn over(
        [r, g, b, a]: [u8; 4],
        fraction: f32,
        base: [f32; 3],
    ) -> [f32; 3] {
        let a = f32::from(a) / 255.0 * fraction;
        let source = [r, g, b].map(|c| f32::from(c) / 255.0);
        std::array::from_fn(|i| source[i] * a + base[i] * (1.0 - a))
    }

    pub(in crate::reader) fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
        let luminance = |rgb: [f32; 3]| {
            let [r, g, b] = rgb.map(|c| {
                if c <= 0.040_45 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn built_in_chrome_meets_wcag_for_text_and_indicators() {
        for (_, choice) in BUILT_INS {
            let theme = theme(choice);
            let ink = theme.color(ColorToken::OsdForeground);
            for mode in [
                BackgroundMode::Themed,
                BackgroundMode::Black,
                BackgroundMode::White,
            ] {
                let surface = over(theme.osd_background(mode), 1.0, [0.0; 3]);
                let fills = [
                    ("surface", surface),
                    ("selected fill", over(ink, alpha::SELECTED_FILL, surface)),
                ];
                for (fill, base) in fills {
                    // WCAG 1.4.3 text and 1.4.11 focus and hover indicators.
                    let pairs = [
                        ("text", 1.0, 4.5),
                        ("muted text", alpha::MUTED_TEXT, 4.5),
                        ("focus ring and selection mark", 1.0, 3.0),
                        ("hover border", alpha::HOVER_BORDER, 3.0),
                    ];
                    for (pair, fraction, minimum) in pairs {
                        let ratio = contrast(over(ink, fraction, base), base);
                        assert!(
                            ratio >= minimum,
                            "{choice:?} {mode:?}: {pair} on {fill} is {ratio:.2}:1, needs {minimum}:1"
                        );
                    }
                }
                // WCAG 1.4.11: the checked theme tile against the surface,
                // and its surface-coloured icon against the tile.
                let tile = over(ink, 1.0, surface);
                let ratio = contrast(tile, surface);
                assert!(
                    ratio >= 3.0,
                    "{choice:?} {mode:?}: checked theme tile is {ratio:.2}:1, needs 3:1"
                );
            }
        }
    }
}
