//! Reader theme selection and publication.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use async_channel::{Receiver, Sender};
use gpui_kit::{
    AppContext as _, ClickEvent, Context, CursorStyle, Div, FocusHandle, FontWeight, Hsla,
    InteractiveElement as _, ParentElement as _, Pixels, Role, StatefulInteractiveElement as _,
    Styled as _, Task, Toggled, Window, div, px, rgba,
};
use lt_command::{Argument, Background, CommandId, Invocation};
use lt_theme::{BackgroundMode, ColorToken, ReaderTheme, ThemeSet};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Light,
    Dark,
    File,
    Safe,
}

static BUILT_INS: LazyLock<ThemeSet> = LazyLock::new(|| {
    ThemeSet::load(include_bytes!("../../data/reader-themes.json"))
        .expect("bundled reader themes are validated")
});

fn built_in(choice: Choice) -> Option<ReaderTheme> {
    let index = match choice {
        Choice::Light => 0,
        Choice::Dark => 1,
        Choice::Safe => 2,
        Choice::File => return None,
    };
    Some(BUILT_INS.variants()[index].clone())
}

#[derive(Clone, Copy)]
enum Control {
    Theme(Choice),
    ThemedCanvas,
    Background(Background),
}

struct Button {
    control: Control,
    label: &'static str,
    focus: FocusHandle,
}

pub(super) struct Appearance {
    pub theme: ReaderTheme,
    pub background: BackgroundMode,
    pub diagnostic: Option<String>,
    pub choice: Choice,
    file: Option<PathBuf>,
    watch: Option<Task<()>>,
    theme_buttons: [Button; 3],
    canvas_buttons: [Button; 3],
}

impl Appearance {
    pub fn new(cx: &mut Context<ReaderView>) -> Self {
        let button = |label, control| Button {
            control,
            label,
            focus: cx.focus_handle().tab_stop(true),
        };
        Self {
            theme: built_in(Choice::Dark).expect("dark is bundled"),
            background: BackgroundMode::Themed,
            diagnostic: None,
            choice: Choice::Dark,
            file: None,
            watch: None,
            theme_buttons: [
                button("Light", Control::Theme(Choice::Light)),
                button("Dark", Control::Theme(Choice::Dark)),
                button("File", Control::Theme(Choice::File)),
            ],
            canvas_buttons: [
                button("Match theme", Control::ThemedCanvas),
                button("Black", Control::Background(Background::Black)),
                button("White", Control::Background(Background::White)),
            ],
        }
    }

    pub fn set_source(
        &mut self,
        source: ThemeSource,
        window: &mut Window,
        cx: &mut Context<ReaderView>,
    ) {
        let choice = match source {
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

    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<ReaderView>) {
        let next = match self.choice {
            Choice::Light => Choice::Dark,
            Choice::Dark if self.file.is_some() => Choice::File,
            Choice::Dark | Choice::File | Choice::Safe => Choice::Light,
        };
        self.select(next, window, cx);
    }

    fn select(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<ReaderView>) {
        self.watch = None;
        self.choice = choice;
        self.diagnostic = None;
        if let Some(theme) = built_in(choice) {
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
        // The full toolbar must fit the File button, Safe theme heading and Filename order.
        let compact = width < px(800.0);
        let mut theme = group(
            "theme-controls",
            if self.choice == Choice::Safe {
                "Safe theme"
            } else {
                "Theme"
            },
            !compact,
        );
        for button in &self.theme_buttons {
            if !matches!(button.control, Control::Theme(Choice::File)) || self.file.is_some() {
                theme = theme.child(button.render(self, ink, cx));
            }
        }
        let mut canvas = group("canvas-controls", "Canvas", !compact)
            .border_l_1()
            .border_color(ink.opacity(alpha::RULE))
            .pl_4();
        if compact {
            canvas = canvas.pl_2();
        }
        for button in &self.canvas_buttons {
            canvas = canvas.child(button.render(self, ink, cx));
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
            toolbar.gap_2().px_3()
        } else {
            toolbar
        }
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

fn group(id: &'static str, label: &'static str, show_heading: bool) -> gpui_kit::Stateful<Div> {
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
        cx: &Context<ReaderView>,
    ) -> impl gpui_kit::IntoElement {
        let control = self.control;
        let (selected, label) = match control {
            Control::Theme(choice) => {
                (appearance.choice == choice, format!("{} theme", self.label))
            }
            Control::ThemedCanvas => (
                appearance.background == BackgroundMode::Themed,
                "Match the canvas to the theme".to_owned(),
            ),
            Control::Background(color) => (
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
            .px_2()
            .h_8()
            .flex()
            .items_center()
            .rounded_md()
            .border_2()
            .border_color(ink.opacity(0.0))
            .hover(move |style| style.border_color(ink.opacity(alpha::HOVER_BORDER)))
            .focus_visible(move |style| style.border_color(ink))
            .on_click(
                cx.listener(move |reader, _: &ClickEvent, window, cx| match control {
                    Control::Theme(choice) => reader.appearance.select(choice, window, cx),
                    Control::ThemedCanvas => {
                        reader.appearance.background = BackgroundMode::Themed;
                        cx.notify();
                    }
                    Control::Background(color) => {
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
    pub(super) fn light_focus(&self) -> &FocusHandle {
        &self.theme_buttons[0].focus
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
        built_in(choice).expect("bundled theme")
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
            }
        }
    }
}
