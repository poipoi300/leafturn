//! The live token inspector, `app.token-inspector`.
//!
//! While it is open the reader marks out the parts of its chrome, and the
//! inspector describes the part under the pointer, or the one chosen with the
//! arrow keys: the theme tokens it paints with, each colour as resolved and
//! as painted, the WCAG contrast of each pair the themes are held to, and the
//! line of the theme file that set each token, followed through its
//! references to the colour they end in. Escape closes it and gives the
//! keyboard back to what had it.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    AnyElement, Bounds, Context, DispatchPhase, ElementId, FocusHandle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseMoveEvent,
    ParentElement as _, Pixels, Point, Role, Stateful, StatefulInteractiveElement as _,
    Styled as _, Window, canvas, div, px,
};
use lt_command::{CommandId, Invocation};
use lt_theme::{
    BackgroundMode, BrushType, ColorToken, Icon, Origin, OriginKind, contrast, hex, over,
};

use super::{
    ReaderView,
    theme::{Appearance, Choice, ThemeOrigin, alpha, paint},
};

/// A part of the reader the inspector describes. Where parts overlap, the
/// later one is the more specific.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Region {
    /// The canvas behind the pages.
    Canvas,
    /// The toolbar.
    Toolbar,
    /// The page list.
    PageList,
    /// The recent books.
    History,
    /// The page slider.
    PageSlider,
    /// The filmstrip.
    Filmstrip,
    /// The toolbar's theme toggle.
    ThemeToggle,
    /// The inspector, which describes nothing.
    Inspector,
}

impl Region {
    /// The parts the arrow keys step through, in reading order.
    const ORDER: [Self; 7] = [
        Self::Canvas,
        Self::Toolbar,
        Self::ThemeToggle,
        Self::PageList,
        Self::History,
        Self::PageSlider,
        Self::Filmstrip,
    ];

    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Canvas => "Canvas",
            Self::Toolbar => "Toolbar",
            Self::PageList => "Page list",
            Self::History => "Recent books",
            Self::PageSlider => "Page slider",
            Self::Filmstrip => "Filmstrip",
            Self::ThemeToggle => "Theme toggle",
            Self::Inspector => "Token inspector",
        }
    }
}

/// A part of the reader and where it was laid out.
type Placed = (Region, Bounds<Pixels>);

/// Where each part of the reader was laid out in the last frame.
#[derive(Clone, Default)]
pub(super) struct Probes(Rc<RefCell<Vec<Placed>>>);

impl Probes {
    /// An element that records the bounds of the positioned element it is a
    /// child of as `region`'s.
    pub fn probe(&self, region: Region) -> AnyElement {
        let probes = self.clone();
        canvas(
            move |bounds, _, _| probes.0.borrow_mut().push((region, bounds)),
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }

    /// The most specific part at `position`.
    fn at(&self, position: Point<Pixels>) -> Option<Region> {
        self.0
            .borrow()
            .iter()
            .filter(|(_, bounds)| bounds.contains(&position))
            .map(|(region, _)| *region)
            .max()
    }

    /// Whether `region` was on screen in the last frame.
    fn shows(&self, region: Region) -> bool {
        self.0.borrow().iter().any(|(shown, _)| *shown == region)
    }

    /// Where `region` was laid out in the last frame.
    #[cfg(test)]
    pub fn bounds(&self, region: Region) -> Option<Bounds<Pixels>> {
        self.0
            .borrow()
            .iter()
            .find(|(shown, _)| *shown == region)
            .map(|(_, bounds)| *bounds)
    }
}

/// The inspector's state.
pub(super) struct TokenInspector {
    open: bool,
    focus: FocusHandle,
    /// What had the keyboard before the inspector opened.
    previous: Option<FocusHandle>,
    /// The part described.
    region: Region,
    probes: Probes,
}

impl TokenInspector {
    pub fn new(cx: &mut Context<ReaderView>) -> Self {
        Self {
            open: false,
            focus: cx.focus_handle().tab_stop(true),
            previous: None,
            region: Region::Canvas,
            probes: Probes::default(),
        }
    }

    /// Whether the inspector is open.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The probe that marks out `region` while the inspector is open.
    pub fn probe(&self, region: Region) -> Option<AnyElement> {
        self.open.then(|| self.probes.probe(region))
    }

    /// The probes, while the inspector is open.
    pub fn probes(&self) -> Option<&Probes> {
        self.open.then_some(&self.probes)
    }

    /// Forgets the last frame's layout, as a new frame starts.
    pub fn start_frame(&self) {
        if self.open {
            self.probes.0.borrow_mut().clear();
        }
    }
}

/// How a swatch is held to WCAG.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Pair {
    /// Decorative: no minimum.
    None,
    /// Against what it is painted on, by at least this ratio.
    Base(f32),
    /// Status text painted on it, by at least this ratio.
    Text(f32),
}

/// One colour of the part described.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Swatch {
    /// What it paints.
    pub role: &'static str,
    /// The token it comes from, if a token sets it.
    pub token: Option<ColorToken>,
    /// The colour as resolved, with its alpha.
    pub color: [u8; 4],
    /// The colour as painted on its base.
    pub painted: [u8; 4],
    /// The contrast the pair reaches and the minimum it needs.
    pub contrast: Option<(f32, f32)>,
    /// Where the colour came from.
    pub source: String,
}

impl Swatch {
    /// Whether the pair meets its minimum, if it has one.
    pub fn passes(&self) -> Option<bool> {
        self.contrast.map(|(ratio, minimum)| ratio >= minimum)
    }

    /// The swatch read out as one line.
    pub fn line(&self) -> String {
        let mut line = format!("{}: {}", self.role, hex(self.color));
        if self.color != self.painted {
            line.push_str(&format!(", painted {}", hex(self.painted)));
        }
        if let Some(token) = self.token {
            line = format!("{line}, {}", token.key());
        }
        if let Some((ratio, minimum)) = self.contrast {
            let verdict = if ratio >= minimum { "passes" } else { "fails" };
            line.push_str(&format!(", contrast {ratio:.2}:1 {verdict} {minimum}:1"));
        }
        line
    }
}

/// What the inspector reads to describe a part.
pub(super) struct Inputs<'a> {
    pub origin: &'a ThemeOrigin,
    pub mode: BackgroundMode,
    /// The canvas colour the chrome is composited over.
    pub canvas: [u8; 4],
    /// The custom canvas's settings and why its image failed, if it did.
    pub custom: (&'a lt_theme::CustomBackground, Option<&'a str>),
    /// The visible theme choices and their unchecked icon tints.
    theme_icons: Vec<(Choice, ColorToken)>,
    theme_choice: Choice,
    settings_tint: ColorToken,
}

impl<'a> Inputs<'a> {
    pub fn of(appearance: &'a Appearance) -> Self {
        Self {
            origin: &appearance.origin,
            mode: appearance.background,
            canvas: appearance.canvas(),
            custom: (&appearance.colors.custom, appearance.canvas_note.as_deref()),
            theme_icons: appearance
                .theme_segments()
                .map(|(_, choice, icon)| (choice, appearance.icon(icon, &[]).1))
                .collect(),
            theme_choice: appearance.choice,
            settings_tint: appearance.icon(Icon::Settings, &[]).1,
        }
    }
}

/// `color` with its alpha scaled by `fraction`, as the chrome fades ink.
fn faded([r, g, b, a]: [u8; 4], fraction: f32) -> [u8; 4] {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "an alpha scaled by a fraction in [0, 1] stays in [0, 255]"
    )]
    let a = (f32::from(a) * fraction).round() as u8;
    [r, g, b, a]
}

/// The swatches of `region`.
pub(super) fn describe(region: Region, inputs: &Inputs) -> Vec<Swatch> {
    let theme = inputs.origin.theme();
    let surface = theme.osd_over(inputs.canvas);
    let ink = theme.color(ColorToken::OsdForeground);
    let swatch = |role, token: ColorToken, fraction: f32, base: [u8; 4], pair: Pair| {
        let color = faded(theme.color(token), fraction);
        let painted = over(color, base);
        let contrast = match pair {
            Pair::None => None,
            Pair::Base(minimum) => Some((contrast(painted, base), minimum)),
            Pair::Text(minimum) => Some((contrast(over(ink, painted), painted), minimum)),
        };
        Swatch {
            role,
            token: Some(token),
            color,
            painted,
            contrast,
            source: source(token, inputs.origin),
        }
    };
    let surface_swatch = |role| {
        swatch(
            role,
            ColorToken::OsdBackground,
            1.0,
            inputs.canvas,
            Pair::Text(4.5),
        )
    };
    let fills = |current: [u8; 4]| {
        [
            swatch(
                "Current fill",
                ColorToken::ListCurrentBackground,
                1.0,
                surface,
                Pair::Text(4.5),
            ),
            swatch(
                "Current mark",
                ColorToken::ListCurrentIndicator,
                1.0,
                current,
                Pair::Base(3.0),
            ),
            swatch(
                "Keyboard outline",
                ColorToken::ListFocusBorder,
                1.0,
                surface,
                Pair::Base(3.0),
            ),
            swatch(
                "Hover fill",
                ColorToken::ListHoverBackground,
                1.0,
                surface,
                Pair::Text(4.5),
            ),
            swatch(
                "Pressed fill",
                ColorToken::ListPressedBackground,
                1.0,
                surface,
                Pair::Text(4.5),
            ),
        ]
    };
    let current = over(theme.color(ColorToken::ListCurrentBackground), surface);
    match region {
        Region::Canvas => {
            let mut swatches = canvas_swatches(inputs);
            swatches.push(surface_swatch("Status surface"));
            swatches
        }
        Region::Toolbar => vec![
            surface_swatch("Surface"),
            swatch(
                "Text",
                ColorToken::OsdForeground,
                1.0,
                surface,
                Pair::Base(4.5),
            ),
            swatch(
                "Muted text",
                ColorToken::OsdForeground,
                alpha::MUTED_TEXT,
                surface,
                Pair::Base(4.5),
            ),
            swatch(
                "Settings icon",
                inputs.settings_tint,
                1.0,
                surface,
                Pair::Base(3.0),
            ),
            swatch(
                "Hover border",
                ColorToken::OsdForeground,
                alpha::HOVER_BORDER,
                surface,
                Pair::Base(3.0),
            ),
            swatch(
                "Divider",
                ColorToken::OsdForeground,
                alpha::RULE,
                surface,
                Pair::None,
            ),
        ],
        Region::ThemeToggle => {
            let tile = over(ink, surface);
            let outline = swatch(
                "Checked tile and focus ring",
                ColorToken::OsdForeground,
                1.0,
                surface,
                Pair::Base(3.0),
            );
            inputs
                .theme_icons
                .iter()
                .map(|&(choice, tint)| {
                    if choice == inputs.theme_choice {
                        let token = ColorToken::OsdBackground;
                        Swatch {
                            role: choice.name(),
                            token: Some(token),
                            color: theme.color(token),
                            painted: surface,
                            contrast: Some((contrast(surface, tile), 3.0)),
                            source: source(token, inputs.origin),
                        }
                    } else {
                        swatch(choice.name(), tint, 1.0, surface, Pair::Base(3.0))
                    }
                })
                .chain([outline])
                .collect()
        }
        Region::PageList | Region::History | Region::Filmstrip => {
            let mut swatches = vec![
                surface_swatch("Surface"),
                swatch(
                    "Text",
                    ColorToken::OsdForeground,
                    1.0,
                    surface,
                    Pair::Base(4.5),
                ),
            ];
            swatches.extend(fills(current));
            swatches
        }
        Region::PageSlider => {
            let mut swatches = vec![surface_swatch("Surface")];
            swatches.push(swatch(
                "Thumb and read track",
                ColorToken::ListCurrentIndicator,
                1.0,
                surface,
                Pair::Base(3.0),
            ));
            swatches.extend(fills(current).into_iter().skip(2));
            swatches
        }
        Region::Inspector => Vec::new(),
    }
}

/// The canvas's own colours, which no token sets unless it is the themed
/// one.
fn canvas_swatches(inputs: &Inputs) -> Vec<Swatch> {
    let plain = |role, color: [u8; 4], source: String| Swatch {
        role,
        token: None,
        color,
        painted: color,
        contrast: None,
        source,
    };
    let theme = inputs.origin.theme();
    match inputs.mode {
        BackgroundMode::Themed => {
            let token = ColorToken::ViewerBackground;
            vec![Swatch {
                role: "Canvas",
                token: Some(token),
                color: theme.color(token),
                painted: inputs.canvas,
                contrast: None,
                source: source(token, inputs.origin),
            }]
        }
        BackgroundMode::Auto => vec![plain(
            "Canvas",
            inputs.canvas,
            format!(
                "Auto: the page's colour, moved from {}",
                ColorToken::ViewerBackground.key()
            ),
        )],
        BackgroundMode::Black => vec![plain(
            "Canvas",
            inputs.canvas,
            "Settings: Background.BlackColor".to_owned(),
        )],
        BackgroundMode::White => vec![plain(
            "Canvas",
            inputs.canvas,
            "Settings: Background.WhiteColor".to_owned(),
        )],
        BackgroundMode::Check | BackgroundMode::CheckDark => {
            let checker = inputs.mode.checker().expect("a checkerboard canvas");
            let pattern = format!("NeeView checkerboard, {} device px squares", checker.cell);
            vec![
                plain("Even squares", checker.even, pattern.clone()),
                plain("Odd squares", checker.odd, pattern),
            ]
        }
        BackgroundMode::Custom => {
            let (custom, failure) = inputs.custom;
            let mut swatches = vec![plain(
                "Custom colour",
                custom.color,
                "Settings: Background.CustomBackground.Color".to_owned(),
            )];
            if custom.brush != BrushType::SolidColor {
                let image = custom.image.as_ref().map_or_else(
                    || "no image chosen".to_owned(),
                    |path| path.display().to_string(),
                );
                let source = match failure {
                    Some(failure) => format!("{image} did not load, painted light grey: {failure}"),
                    None => format!("{image}, {:?}", custom.brush),
                };
                swatches.push(plain("Custom image", inputs.canvas, source));
            }
            swatches
        }
    }
}

/// Where `token`'s value came from: the file and line that set it, and each
/// reference it follows to the colour it ends in.
pub(super) fn source(token: ColorToken, origin: &ThemeOrigin) -> String {
    let provenance = origin.provenance();
    let place = |found: &Origin| -> String {
        if found.kind == OriginKind::Default {
            return "Leafturn default".to_owned();
        }
        let file = found.file.as_deref().unwrap_or(&origin.file);
        found
            .line
            .map_or_else(|| file.to_owned(), |line| format!("{file}:{line}"))
    };
    let mut parts = Vec::new();
    for (index, (name, found)) in provenance.chain(token.key()).into_iter().enumerate() {
        let written = match found.kind {
            OriginKind::Kit(key) => format!("{key} = {}", found.expression),
            _ if index == 0 => found.expression.clone(),
            _ => format!("{name} = {}", found.expression),
        };
        parts.push(format!("{written} ({})", place(found)));
    }
    parts.join(" → ")
}

impl ReaderView {
    /// Opens or closes the inspector, for `app.token-inspector`.
    pub fn dispatch_token_inspector(
        &mut self,
        command: Invocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if command.id() != CommandId::TokenInspector {
            return false;
        }
        if self.inspector.open {
            self.close_inspector(window, cx);
        } else {
            self.inspector.previous = window.focused(cx);
            self.inspector.open = true;
            self.inspector.focus.focus(window, cx);
            cx.notify();
        }
        true
    }

    /// Closes the inspector and gives the keyboard back to what had it, or to
    /// the page when that panel has closed meanwhile.
    fn close_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inspector.open = false;
        self.inspector
            .previous
            .take()
            .filter(|handle| self.on_screen(handle))
            .unwrap_or_else(|| self.focus.clone())
            .focus(window, cx);
        cx.notify();
    }

    /// Follows the pointer anywhere in the window while the inspector is open,
    /// including over occluded chrome such as the page slider bar.
    pub(super) fn inspector_pointer_tracker(&self, cx: &Context<Self>) -> impl IntoElement {
        let reader = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, (), window, _| {
                let reader = reader.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = reader.update(cx, |reader, cx| {
                            if reader.inspector.is_open() && !reader.palette_open() {
                                reader.inspector_pointer(event, window, cx);
                            }
                        });
                    }
                });
            },
        )
        .absolute()
        .size_full()
    }

    /// The pointer moved: describe the part beneath it.
    pub(super) fn inspector_pointer(
        &mut self,
        event: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let found = self.inspector.probes.at(event.position);
        if let Some(region) = found.filter(|region| *region != Region::Inspector)
            && region != self.inspector.region
        {
            self.inspector.region = region;
            cx.notify();
        }
    }

    fn inspector_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let step: isize = match event.keystroke.key.as_str() {
            "escape" if !modifiers.modified() => {
                self.close_inspector(window, cx);
                cx.stop_propagation();
                return;
            }
            // Left and Right still turn pages, so the inspector can follow them.
            "up" if !modifiers.modified() => -1,
            "down" if !modifiers.modified() => 1,
            _ => return,
        };
        let shown: Vec<Region> = Region::ORDER
            .into_iter()
            .filter(|region| {
                matches!(region, Region::Canvas | Region::Toolbar)
                    || self.inspector.probes.shows(*region)
            })
            .collect();
        let at = shown
            .iter()
            .position(|region| *region == self.inspector.region)
            .unwrap_or(0);
        let next = at
            .checked_add_signed(step)
            .map_or(shown.len() - 1, |next| next % shown.len());
        self.inspector.region = shown[next];
        cx.notify();
        cx.stop_propagation();
    }

    /// The inspector's panel, while it is open.
    pub(super) fn token_inspector_panel(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Stateful<gpui_kit::Div>> {
        if !self.inspector.open {
            return None;
        }
        let appearance = &self.appearance;
        let ink = appearance.foreground();
        let surface = appearance.surface();
        let region = self.inspector.region;
        let swatches = describe(region, &Inputs::of(appearance));
        let origin = &appearance.origin;
        let theme_name = origin.name().unwrap_or("Unnamed theme");
        let top = appearance.metrics().toolbar + 8.0;
        let size = self.reader_bounds(window).size;
        let mut panel = div()
            .id("token-inspector")
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Right, cx.listener(Self::button_released_away))
            .role(Role::Dialog)
            .aria_label(format!("Token inspector: {}", region.name()))
            .track_focus(&self.inspector.focus)
            .on_key_down(cx.listener(Self::inspector_key))
            .absolute()
            .top(px(top))
            .left(px(8.0))
            .w(px(440.0_f32.min(f32::from(size.width) - 16.0)))
            .max_h(px((f32::from(size.height) - top - 8.0).max(0.0)))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_lg()
            .border_2()
            .border_color(ink.opacity(alpha::DIAGNOSTIC_BORDER))
            .focus_visible(move |style| style.border_color(ink))
            .bg(surface)
            .text_color(ink)
            .text_size(px(12.0))
            .child(self.inspector.probes.probe(Region::Inspector))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(14.0))
                    .child(format!("Token inspector · {}", region.name())),
            )
            .child(
                div()
                    .text_color(ink.opacity(alpha::MUTED_TEXT))
                    .child(format!("{theme_name} · {}", origin.file)),
            );
        for (index, swatch) in swatches.iter().enumerate() {
            panel = panel.child(swatch_row(index, swatch, ink));
        }
        if let Some(pack) = appearance.look_pack() {
            let name = pack.name();
            for note in pack.diagnostics().iter().chain(&self.look.keymap_note) {
                panel = panel.child(
                    div()
                        .text_color(ink.opacity(alpha::MUTED_TEXT))
                        .child(format!("Look pack {name}: {note}")),
                );
            }
        }
        Some(
            panel.child(
                div()
                    .text_color(ink.opacity(alpha::MUTED_TEXT))
                    .child("Point at the chrome, or press Up and Down · Escape closes"),
            ),
        )
    }
}

/// One swatch: a chip of the painted colour, its role, token and contrast,
/// and where it came from.
fn swatch_row(index: usize, swatch: &Swatch, ink: Hsla) -> impl IntoElement {
    let verdict = match swatch.passes() {
        Some(true) => "✓",
        Some(false) => "✗ fails",
        None => "",
    };
    let contrast = swatch
        .contrast
        .map(|(ratio, minimum)| format!("{ratio:.2}:1 {verdict} (needs {minimum}:1)"))
        .unwrap_or_default();
    let painted = if swatch.color == swatch.painted {
        hex(swatch.color)
    } else {
        format!("{} → {}", hex(swatch.color), hex(swatch.painted))
    };
    div()
        .id(ElementId::NamedInteger("token-swatch".into(), index as u64))
        .role(Role::Group)
        .aria_label(format!("{}. From {}", swatch.line(), swatch.source))
        .flex()
        .gap_2()
        .child(
            div()
                .mt(px(2.0))
                .size(px(14.0))
                .flex_shrink_0()
                .rounded_sm()
                .border_1()
                .border_color(ink.opacity(alpha::DIAGNOSTIC_BORDER))
                .bg(paint(swatch.painted)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().font_weight(FontWeight::MEDIUM).child(swatch.role))
                        .children(swatch.token.map(|token| token.key())),
                )
                .child(format!("{painted}  {contrast}"))
                .child(
                    div()
                        .text_color(ink.opacity(alpha::MUTED_TEXT))
                        .child(swatch.source.clone()),
                ),
        )
}

#[cfg(test)]
mod tests;
