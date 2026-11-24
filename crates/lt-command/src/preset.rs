//! The input presets and the input settings that act on a binding.
//!
//! NeeView 46.3 builds its default shortcuts from `Command.PresetInputScheme`
//! and `Command.PresetPageReadOrder` in `CommandTable.CreateDefaultMemento`,
//! and decides whether a page move runs reversed in `CommandTools`. This module
//! holds the pure parts: the presets, the five `Command` settings, the
//! shortcuts a command has under a preset, and the reversal rule.

use lt_core::book_setting::ReadOrder;

use crate::{Argument, CommandSpec, InputScheme, Invocation, ParameterSchema};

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
    /// The six combinations NeeView offers, in a fixed order.
    pub const ALL: [Self; 6] = {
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

/// One default shortcut of a command, as a single trigger spelling.
#[derive(Clone, Debug, PartialEq)]
pub struct PresetShortcut {
    /// Which of the command's upstream names the shortcut belongs to; native
    /// shortcuts belong to the first.
    pub variant: u8,
    /// One trigger in NeeView's spelling, such as `LeftClick`.
    pub trigger: String,
    /// The parameter the shortcut supplies. `None` is the command's default.
    pub argument: Option<Argument>,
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
    /// `page.right` own, and adds its native shortcut. Native shortcuts name
    /// a place, not a direction, so a reversible command's never reverses.
    pub fn preset_shortcuts(&self, preset: Preset) -> Vec<PresetShortcut> {
        let native_argument = match self.parameters {
            ParameterSchema::Optional(Argument::Reversible(_)) => Some(Argument::Reversible(false)),
            _ => None,
        };
        let mut shortcuts: Vec<PresetShortcut> = self
            .native_shortcut
            .into_iter()
            .flat_map(|shortcut| shortcut.split(','))
            .map(|trigger| PresetShortcut {
                variant: 0,
                trigger: trigger.to_owned(),
                argument: native_argument,
            })
            .collect();
        let swapped = preset.order == PageReadOrder::LeftToRight;
        for (variant, binding) in self.legacy.iter().enumerate() {
            let source = match self.pair {
                Some(partner) if swapped => &partner.spec().legacy[0],
                _ => binding,
            };
            let upstream = source.preset_shortcut(preset.scheme);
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
                    .map(|trigger| PresetShortcut {
                        variant: u8::try_from(variant).expect("a command has few upstream names"),
                        trigger: trigger.to_owned(),
                        argument: binding.argument,
                    }),
            );
        }
        shortcuts
    }
}
