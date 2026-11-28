//! The input schemes and the keys Leafturn's own schemes add to Type A.
//!
//! `TypeA`, `TypeB` and `TypeC` come from NeeView's `CreateDefaultMemento`.
//! `Modern`, `Vim` and `Mpv` are Leafturn's. Each starts from Type A, so the
//! mouse, wheel, gesture and tap-zone bindings stay familiar, removes the keys
//! its conventions claim for something else, and adds its own. The tables here
//! are the only place those keys are written; the keymap tests prove every
//! scheme binds each trigger once, in both reading orders.

use crate::{
    Argument, CommandId, CommandSpec, InputScheme, PageReadOrder, ParameterSchema, PresetShortcut,
};

impl InputScheme {
    /// Every scheme: NeeView's three, then Leafturn's, in a fixed order.
    pub const ALL: [Self; 6] = [
        Self::TypeA,
        Self::TypeB,
        Self::TypeC,
        Self::Modern,
        Self::Vim,
        Self::Mpv,
    ];

    /// Whether NeeView 46.3 has the scheme, rather than Leafturn.
    pub const fn is_neeview(self) -> bool {
        matches!(self, Self::TypeA | Self::TypeB | Self::TypeC)
    }

    /// The scheme's spelling in `keymap.toml` and in NeeView's settings.
    pub const fn name(self) -> &'static str {
        match self {
            Self::TypeA => "TypeA",
            Self::TypeB => "TypeB",
            Self::TypeC => "TypeC",
            Self::Modern => "Modern",
            Self::Vim => "Vim",
            Self::Mpv => "Mpv",
        }
    }

    /// The scheme as a person reads it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::TypeA => "Type A",
            Self::TypeB => "Type B",
            Self::TypeC => "Type C",
            Self::Modern => "Modern",
            Self::Vim => "Vim",
            Self::Mpv => "mpv",
        }
    }

    /// The scheme spelled `name`, in the case [`Self::name`] gives.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scheme| scheme.name() == name)
    }

    /// The NeeView scheme whose upstream shortcuts the scheme starts from.
    pub(crate) const fn upstream(self) -> Self {
        match self {
            Self::TypeB => Self::TypeB,
            Self::TypeC => Self::TypeC,
            _ => Self::TypeA,
        }
    }

    pub(crate) const fn overlay(self) -> Option<&'static Overlay> {
        match self {
            Self::TypeA | Self::TypeB | Self::TypeC => None,
            Self::Modern => Some(&MODERN),
            Self::Vim => Some(&VIM),
            Self::Mpv => Some(&MPV),
        }
    }
}

/// One command's keys in a Leafturn scheme.
pub(crate) struct Key {
    command: CommandId,
    /// Which upstream name of the command the keys belong to.
    variant: u8,
    /// Comma-separated triggers.
    triggers: &'static str,
    /// Whether the keys name a side, so that a left-to-right preset gives them
    /// to the command's partner like NeeView's `Left` and `Right`. Other keys
    /// name a place or a step, and never reverse.
    directional: bool,
}

const fn key(command: CommandId, triggers: &'static str) -> Key {
    Key {
        command,
        variant: 0,
        triggers,
        directional: false,
    }
}

const fn side(command: CommandId, triggers: &'static str) -> Key {
    Key {
        directional: true,
        ..key(command, triggers)
    }
}

const fn variant(command: CommandId, variant: u8, triggers: &'static str) -> Key {
    Key {
        variant,
        ..key(command, triggers)
    }
}

/// A Leafturn scheme: what it takes from Type A and the native shortcuts, and
/// what it adds.
pub(crate) struct Overlay {
    /// Triggers that no command has in the scheme, whether NeeView's or
    /// Leafturn's native.
    drop: &'static [&'static str],
    keys: &'static [Key],
}

impl Overlay {
    pub(crate) fn drops(&self, trigger: &str) -> bool {
        self.drop.contains(&trigger)
    }

    /// Adds the scheme's keys for `spec`. A directional key given to a command
    /// in a pair belongs to its partner under a left-to-right preset.
    pub(crate) fn extend(
        &self,
        spec: &CommandSpec,
        order: PageReadOrder,
        shortcuts: &mut Vec<PresetShortcut>,
    ) {
        for key in self.keys {
            let owner = match key.command.spec().pair {
                Some(partner) if key.directional && order == PageReadOrder::LeftToRight => partner,
                _ => key.command,
            };
            if owner != spec.id {
                continue;
            }
            // A key that names a place runs the command as written. The
            // default parameter would let a book's direction reverse it.
            let argument = match spec.parameters {
                ParameterSchema::Optional(Argument::Reversible(_)) if !key.directional => {
                    Some(Argument::Reversible(false))
                }
                _ => None,
            };
            shortcuts.extend(key.triggers.split(',').map(|trigger| PresetShortcut {
                variant: key.variant,
                trigger: trigger.to_owned(),
                argument,
                native: false,
            }));
        }
    }
}

use CommandId::{
    FirstPage, FitToWindow, FlipHorizontal, Fullscreen, LastPage, NextBook, NextOnePage, NextPage,
    PageLeft, PageRight, PanView, PreviousBook, PreviousOnePage, PreviousPage, QuickOpen,
    RefitView, ResetView, RotateLeft, RotateRight, ToggleHistory, ToggleLoupe, ZoomIn, ZoomOut,
};

/// A desktop image reader's keys: Space turns pages, the wheel zooms with Ctrl
/// held, and Shift with an arrow steps one page.
const MODERN: Overlay = Overlay {
    drop: &[],
    keys: &[
        key(NextPage, "Space"),
        key(PreviousPage, "Shift+Space"),
        side(NextOnePage, "Shift+Left"),
        side(PreviousOnePage, "Shift+Right"),
        key(ZoomIn, "Ctrl+WheelUp"),
        key(ZoomOut, "Ctrl+WheelDown"),
        key(Fullscreen, "Alt+Enter"),
        key(FlipHorizontal, "Shift+H"),
        key(ToggleLoupe, "L"),
    ],
};

/// Vi-style keys. `h` and `l` turn towards the left and right, `j` and `k`
/// pan down and up, `g` and `G` jump to the first and last page. The history
/// panel gives up `H`, which `h` needs.
const VIM: Overlay = Overlay {
    drop: &["H"],
    keys: &[
        key(PageLeft, "H"),
        key(PageRight, "L"),
        variant(PanView, 1, "J"),
        variant(PanView, 0, "K"),
        key(FirstPage, "G"),
        key(LastPage, "Shift+G"),
        key(NextPage, "Space"),
        key(PreviousPage, "Shift+Space"),
        side(NextOnePage, "Shift+H"),
        side(PreviousOnePage, "Shift+L"),
        key(NextBook, "N"),
        key(PreviousBook, "Shift+N"),
        key(QuickOpen, "/"),
        key(Fullscreen, "Shift+F"),
        key(ToggleHistory, "Ctrl+H"),
    ],
};

/// mpv-style keys. Space and the arrows move, `.` and `,` step one page,
/// Backspace resets the view, `f` is fullscreen, `r` and Shift with it
/// rotate. The stretch-to-window and refit keys give up `F` and `R` and move
/// to Shift+F and Ctrl+R.
const MPV: Overlay = Overlay {
    drop: &["F", "R", "Shift+R"],
    keys: &[
        key(NextPage, "Space"),
        key(PreviousPage, "Shift+Space"),
        key(NextOnePage, "."),
        key(PreviousOnePage, "OemComma"),
        side(NextOnePage, "Shift+Left"),
        side(PreviousOnePage, "Shift+Right"),
        key(ResetView, "Backspace"),
        key(Fullscreen, "F"),
        key(FitToWindow, "Shift+F"),
        key(RotateRight, "R"),
        key(RotateLeft, "Shift+R"),
        key(RefitView, "Ctrl+R"),
        key(ToggleLoupe, "M"),
    ],
};
