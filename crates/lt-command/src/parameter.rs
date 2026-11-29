//! Typed parameters shared by bindings, replay and palette prompts.

pub use lt_core::pan_zoom::{Direction, LineBreakStop, ScrollPattern};
use lt_core::{book_setting::ReadOrder, stretch::StretchCycle, strip::StripOrientation};

/// What a boolean command should do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToggleMode {
    /// Invert the current value.
    Toggle,
    /// Set the value to true.
    On,
    /// Set the value to false.
    Off,
}

impl ToggleMode {
    /// Applies this operation to the current value.
    pub const fn apply(self, current: bool) -> bool {
        match self {
            Self::Toggle => !current,
            Self::On => true,
            Self::Off => false,
        }
    }
}

/// Reader canvases a background command selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Background {
    /// The theme's canvas. Leafturn's; NeeView has no command for it.
    Themed,
    /// Dark canvas.
    Black,
    /// Light canvas.
    White,
    /// A colour taken from the page on screen.
    Auto,
    /// A light checkerboard, which shows where a page is transparent.
    Check,
    /// A dark checkerboard.
    CheckDark,
    /// The configured custom colour or image.
    Custom,
}

/// A scroll-then-turn command's settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollPage {
    /// Honor the user's page-direction reversal preference.
    pub reversible: bool,
    /// Scroll traversal pattern.
    pub pattern: ScrollPattern,
    /// Fraction of a viewport per scroll step.
    pub fraction: f64,
    /// Additional distance before turning at the edge.
    pub end_margin: f64,
    /// Pause duration in seconds.
    pub stop_seconds: f64,
    /// Which line breaks may pause.
    pub stop_at: LineBreakStop,
    /// Traverse a facing spread as one surface.
    pub pages_as_one: bool,
}

/// Parameter values accepted by Phase 1 actions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Argument {
    /// Honor the user's page-direction reversal preference.
    Reversible(bool),
    /// Traverse a page and then turn.
    ScrollPage(ScrollPage),
    /// One-based position in the current ordered page list.
    PageNumber(usize),
    /// Allow a page-mode cycle to wrap.
    PageModeLoop(bool),
    /// Target reading direction.
    ReadOrder(ReadOrder),
    /// An explicit value or a toggle.
    Toggle(ToggleMode),
    /// Cycle through the configured stretch presets.
    StretchCycle(StretchCycle),
    /// Apply the stretch preset as a toggle.
    StretchToggle(bool),
    /// Viewport movement.
    Pan {
        /// Physical movement direction.
        direction: Direction,
        /// Fraction of the viewport per step.
        fraction: f64,
        /// Allow movement across the primary axis.
        allow_cross_scroll: bool,
    },
    /// Relative zoom step.
    Zoom {
        /// Relative change in scale.
        fraction: f64,
        /// Snap to the default scale when crossing it.
        snap_to_default: bool,
    },
    /// Page rotation.
    Rotate {
        /// Positive angle in degrees, in the direction named by the command.
        degrees: i32,
        /// Refit after rotation.
        stretch: bool,
    },
    /// Options for returning focus to the page.
    Focus {
        /// Close open panels on focus.
        close_panels: bool,
        /// Allow toggling focus back.
        toggle: bool,
    },
    /// Canvas color.
    Background(Background),
    /// The id of an effect profile.
    EffectProfile(i32),
    /// Primary layout axis for continuous strip / panorama mode.
    StripOrientation(StripOrientation),
}

macro_rules! argument_kinds {
    ($( $(#[$doc:meta])* $kind:ident $pattern:tt),+ $(,)?) => {
        /// Type of value a binding or palette prompt supplies.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum ArgumentKind {
            $( $(#[$doc])* $kind, )+
        }

        impl Argument {
            /// Type of this value.
            pub const fn kind(self) -> ArgumentKind {
                match self {
                    $(Self::$kind $pattern => ArgumentKind::$kind,)+
                }
            }
        }
    };
}

argument_kinds! {
    /// A page-direction reversal preference.
    Reversible(_),
    /// Scroll-then-turn settings.
    ScrollPage(_),
    /// A one-based page number.
    PageNumber(_),
    /// Whether a page-mode cycle wraps.
    PageModeLoop(_),
    /// A reading direction.
    ReadOrder(_),
    /// A boolean value or toggle.
    Toggle(_),
    /// Which supported stretch presets to cycle through.
    StretchCycle(_),
    /// Whether a stretch preset toggles.
    StretchToggle(_),
    /// A viewport movement.
    Pan { .. },
    /// A zoom step.
    Zoom { .. },
    /// A page rotation.
    Rotate { .. },
    /// Options for returning focus.
    Focus { .. },
    /// A canvas color.
    Background(_),
    /// An effect profile's id.
    EffectProfile(_),
    /// A strip orientation.
    StripOrientation(_),
}

/// What an invocation accepts and supplies when a value is omitted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ParameterSchema {
    /// The command takes no parameter.
    None,
    /// A typed parameter with a default.
    Optional(Argument),
    /// A typed parameter the caller must supply.
    Required(ArgumentKind),
}

/// Why an invocation could not be constructed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgumentError {
    /// The action takes no parameter.
    Unexpected,
    /// The caller omitted a required parameter.
    Missing(ArgumentKind),
    /// The caller supplied a different kind of parameter.
    WrongKind {
        /// Kind the schema requires.
        expected: ArgumentKind,
        /// Kind the caller supplied.
        actual: ArgumentKind,
    },
}

impl ParameterSchema {
    pub(crate) fn resolve(
        self,
        argument: Option<Argument>,
    ) -> Result<Option<Argument>, ArgumentError> {
        match (self, argument) {
            (Self::None, None) => Ok(None),
            (Self::None, Some(_)) => Err(ArgumentError::Unexpected),
            (Self::Optional(default), None) => Ok(Some(default)),
            (Self::Required(kind), None) => Err(ArgumentError::Missing(kind)),
            (Self::Optional(default), Some(argument)) => accept(default.kind(), argument),
            (Self::Required(kind), Some(argument)) => accept(kind, argument),
        }
    }
}

fn accept(expected: ArgumentKind, argument: Argument) -> Result<Option<Argument>, ArgumentError> {
    let actual = argument.kind();
    if expected == actual {
        Ok(Some(argument))
    } else {
        Err(ArgumentError::WrongKind { expected, actual })
    }
}
