//! The input presets and the input settings that act on a binding.
//!
//! NeeView 46.3 builds its default shortcuts from `Command.PresetInputScheme`
//! and `Command.PresetPageReadOrder` in `CommandTable.CreateDefaultMemento`,
//! and decides whether a page move runs reversed in `CommandTools`. This module
//! holds the pure parts: the presets, the five `Command` settings, the
//! shortcuts a command has under a preset, and the reversal rule.

use lt_core::book_setting::ReadOrder;

use crate::{Argument, CommandSpec, InputScheme, Invocation, LegacyBinding, ParameterSchema};

/// `Command.PresetPageReadOrder`: the reading direction the default shortcuts
/// assume. NeeView's default is `RightToLeft`, the base the table is written
/// for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PageReadOrder {
    /// The base shortcuts: a left click moves forward.
    #[default]
    RightToLeft,
    /// Each pair of page commands trades its shortcuts.
    LeftToRight,
}

impl PageReadOrder {
    /// Both orders, right to left first.
    pub const ALL: [Self; 2] = [Self::RightToLeft, Self::LeftToRight];

    /// The order as a person reads it, in lower case.
    pub const fn label(self) -> &'static str {
        match self {
            Self::RightToLeft => "right to left",
            Self::LeftToRight => "left to right",
        }
    }

    /// The preset's order as a book reading order.
    pub const fn read_order(self) -> ReadOrder {
        match self {
            Self::RightToLeft => ReadOrder::RightToLeft,
            Self::LeftToRight => ReadOrder::LeftToRight,
        }
    }
}

/// The two presets a default keymap is a function of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Preset {
    /// `Command.PresetInputScheme`.
    pub scheme: InputScheme,
    /// `Command.PresetPageReadOrder`.
    pub order: PageReadOrder,
}

impl Preset {
    /// The preset as a person reads it: `Vim, left to right`.
    pub fn label(self) -> String {
        format!("{}, {}", self.scheme.label(), self.order.label())
    }

    /// The six combinations NeeView offers, in a fixed order.
    pub const NEEVIEW: [Self; 6] = {
        const fn at(scheme: InputScheme, order: PageReadOrder) -> Preset {
            Preset { scheme, order }
        }
        use InputScheme::{TypeA, TypeB, TypeC};
        use PageReadOrder::{LeftToRight, RightToLeft};
        [
            at(TypeA, RightToLeft),
            at(TypeA, LeftToRight),
            at(TypeB, RightToLeft),
            at(TypeB, LeftToRight),
            at(TypeC, RightToLeft),
            at(TypeC, LeftToRight),
        ]
    };

    /// Every scheme in both reading orders, NeeView's first, in a fixed
    /// order.
    pub const ALL: [Self; 12] = {
        let mut all = [Self::NEEVIEW[0]; 12];
        let mut scheme = 0;
        while scheme < InputScheme::ALL.len() {
            all[scheme * 2] = Self {
                scheme: InputScheme::ALL[scheme],
                order: PageReadOrder::RightToLeft,
            };
            all[scheme * 2 + 1] = Self {
                scheme: InputScheme::ALL[scheme],
                order: PageReadOrder::LeftToRight,
            };
            scheme += 1;
        }
        all
    };
}

/// The `Command` settings that shape input, with NeeView 46.3's defaults
/// (`NeeView/Config/CommandConfig.cs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputSettings {
    /// The presets the default keymap is built from.
    pub preset: Preset,
    /// `IsAccessKeyEnabled`: a plain Alt chord that no binding uses may reach
    /// the interface's access keys. Off, it is consumed.
    pub access_key_enabled: bool,
    /// `IsReversePageMove`: a reversible page command runs as its partner
    /// when the book's direction is not the preset's.
    pub reverse_page_move: bool,
    /// `IsReversePageMoveWheel`: the vertical wheel's commands may reverse.
    pub reverse_page_move_wheel: bool,
    /// `IsReversePageMoveHorizontalWheel`: the same for the horizontal wheel.
    pub reverse_page_move_horizontal_wheel: bool,
    /// `IsHorizontalWheelLimitedOnce`: one command per tilt of the wheel.
    pub horizontal_wheel_limited_once: bool,
}

impl Default for InputSettings {
    fn default() -> Self {
        Self {
            preset: Preset::default(),
            access_key_enabled: true,
            reverse_page_move: true,
            reverse_page_move_wheel: false,
            reverse_page_move_horizontal_wheel: true,
            horizontal_wheel_limited_once: true,
        }
    }
}

/// Which device raised a command, as far as reversal is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// A key, a mouse button or a touch: reversal always applies.
    Discrete,
    /// The vertical wheel.
    Wheel,
    /// The horizontal wheel.
    HorizontalWheel,
}

impl InputSettings {
    /// Whether a command raised by `source` may be swapped for its partner.
    /// `CommandParameterArgs.AllowReverse` is true for everything but the
    /// wheels, which each have a setting.
    pub const fn allows_reversal(&self, source: Source) -> bool {
        match source {
            Source::Discrete => true,
            Source::Wheel => self.reverse_page_move_wheel,
            Source::HorizontalWheel => self.reverse_page_move_horizontal_wheel,
        }
    }

    /// `CommandTools.ResolveCommand`: a reversible page command with a partner
    /// runs as the partner when `IsReversePageMove` is on and the book's
    /// direction differs from the preset's.
    #[must_use]
    pub fn resolve(&self, invocation: Invocation, source: Source, book: ReadOrder) -> Invocation {
        let spec = invocation.id().spec();
        let reversible = matches!(
            invocation.argument(),
            Some(
                Argument::Reversible(true)
                    | Argument::ScrollPage(crate::ScrollPage {
                        reversible: true,
                        ..
                    })
            )
        );
        let Some(partner) = spec.pair.filter(|_| reversible) else {
            return invocation;
        };
        if self.allows_reversal(source)
            && self.reverse_page_move
            && book != self.preset.order.read_order()
        {
            Invocation {
                id: partner,
                argument: invocation.argument(),
            }
        } else {
            invocation
        }
    }
}

/// One default binding of a command, as a single spelling.
#[derive(Clone, Debug, PartialEq)]
pub struct PresetShortcut {
    /// Which of the command's upstream names the binding belongs to; native
    /// bindings belong to the first.
    pub variant: u8,
    /// One trigger in NeeView's spelling, such as `LeftClick`, or a key
    /// sequence of Leafturn's, its chords separated by spaces (`Ctrl+K I`).
    /// A mouse gesture is NeeView's stroke letters (`UD`) and a touch is its
    /// tap zone (`TouchL1`).
    pub trigger: String,
    /// The parameter the binding supplies. `None` is the command's default.
    pub argument: Option<Argument>,
    /// Leafturn adds the binding, rather than NeeView's preset.
    pub native: bool,
}

fn swap_wheel(shortcut: &str) -> String {
    shortcut
        .replace("WheelUp", "\u{0}")
        .replace("WheelDown", "WheelUp")
        .replace('\u{0}', "WheelDown")
}

impl CommandSpec {
    /// The shortcuts the command has under `preset` and no user changes.
    ///
    /// Upstream's shortcut for the input scheme comes first. Under a
    /// left-to-right preset a command in a pair takes its partner's, with the
    /// wheel directions exchanged. Leafturn then removes the tokens in
    /// [`crate::LegacyBinding::reader_drop`], which `page.left` and
    /// `page.right` own, and adds its native shortcuts, which come first and
    /// may be key sequences. Native shortcuts name a place, not a direction,
    /// so a reversible command's never reverses. Under one of Leafturn's own
    /// schemes the upstream shortcuts are Type A's, less the tokens the scheme
    /// removes from both lists, followed by the scheme's keys.
    pub fn preset_shortcuts(&self, preset: Preset) -> Vec<PresetShortcut> {
        let native_argument = match self.parameters {
            ParameterSchema::Optional(Argument::Reversible(_)) => Some(Argument::Reversible(false)),
            _ => None,
        };
        let overlay = preset.scheme.overlay();
        let dropped = |trigger: &str| overlay.is_some_and(|overlay| overlay.drops(trigger));
        let mut shortcuts: Vec<PresetShortcut> = self
            .native_shortcut
            .into_iter()
            .flat_map(|shortcut| shortcut.split(','))
            .filter(|trigger| !dropped(trigger))
            .map(|trigger| PresetShortcut {
                variant: 0,
                trigger: trigger.to_owned(),
                argument: native_argument,
                native: true,
            })
            .collect();
        let swapped = preset.order == PageReadOrder::LeftToRight;
        for (variant, binding) in self.legacy.iter().enumerate() {
            let source = self.preset_source(binding, preset);
            let upstream = source.preset_shortcut(preset.scheme.upstream());
            let upstream = if swapped && self.pair.is_some() {
                swap_wheel(upstream)
            } else {
                upstream.to_owned()
            };
            shortcuts.extend(
                upstream
                    .split(',')
                    .filter(|trigger| !trigger.is_empty())
                    .filter(|trigger| !binding.reader_drop.split(',').any(|drop| drop == *trigger))
                    .filter(|trigger| !dropped(trigger))
                    .map(|trigger| PresetShortcut {
                        variant: u8::try_from(variant).expect("a command has few upstream names"),
                        trigger: trigger.to_owned(),
                        argument: binding.argument,
                        native: false,
                    }),
            );
        }
        if let Some(overlay) = overlay {
            overlay.extend(self, preset.order, &mut shortcuts);
        }
        shortcuts
    }

    /// The mouse gestures the command has under `preset`, as NeeView's
    /// stroke letters (`UD`). The input scheme leaves gestures alone; a
    /// left-to-right preset gives a command in a pair its partner's, as
    /// `CommandTable.CreateDefaultMemento` does. Leafturn's schemes keep
    /// Type A's gestures.
    pub fn preset_gestures(&self, preset: Preset) -> Vec<PresetShortcut> {
        self.legacy
            .iter()
            .enumerate()
            .filter_map(|(variant, binding)| {
                let gesture = self.preset_source(binding, preset).mouse_gesture;
                (!gesture.is_empty()).then(|| PresetShortcut {
                    variant: u8::try_from(variant).expect("a command has few upstream names"),
                    trigger: gesture.to_owned(),
                    argument: binding.argument,
                    native: false,
                })
            })
            .collect()
    }

    /// The tap zones the command has in every preset (`TouchL1`). Touch stays
    /// with its command whatever the reading order.
    pub fn preset_touches(&self) -> Vec<PresetShortcut> {
        self.legacy
            .iter()
            .enumerate()
            .flat_map(|(variant, binding)| {
                binding
                    .touch
                    .split(',')
                    .filter(|zone| !zone.is_empty())
                    .map(move |zone| PresetShortcut {
                        variant: u8::try_from(variant).expect("a command has few upstream names"),
                        trigger: zone.to_owned(),
                        argument: binding.argument,
                        native: false,
                    })
            })
            .collect()
    }

    /// The upstream name whose defaults `binding` takes under `preset`: its
    /// own, or under a left-to-right preset its partner's.
    fn preset_source(
        &self,
        binding: &'static LegacyBinding,
        preset: Preset,
    ) -> &'static LegacyBinding {
        match self.pair {
            Some(partner) if preset.order == PageReadOrder::LeftToRight => {
                &partner.spec().legacy[0]
            }
            _ => binding,
        }
    }
}
