//! Headless command identity, compatibility lookup and reader queries.
//! The reader owns action dispatch and supplies the state used by these queries.

mod legacy;
mod parameter;
mod preset;
mod roster;
mod scene;
mod scheme;
mod state;

pub use legacy::{
    CloneNumber, DeferredPhase, Disposition, LegacyName, LegacyResolution, NameError, RetiredAlias,
    ScriptEvent, ScriptReference, resolve_neeview,
};
pub use lt_core::stretch::StretchMode as Stretch;
pub use lt_core::strip::StripOrientation;
pub use parameter::{
    Argument, ArgumentError, ArgumentKind, Background, Direction, LineBreakStop, ParameterSchema,
    ScrollPage, ScrollPattern, ToggleMode,
};
pub use preset::{InputSettings, PageReadOrder, Preset, PresetShortcut, Source};
pub use roster::CommandId;
pub use scene::{ORBIT_STEP, PAN_STEP, SceneCameraDelta, ZOOM_STEP};
pub use state::{
    Availability, BookDirection, BookState, Checked, DisabledReason, ReaderState, TurnDirection,
    WindowState,
};

/// When an executed command may display an on-screen message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OsdPolicy {
    /// Display a message regardless of chrome visibility.
    Always,
    /// Display a message when the reader chrome is hidden.
    WhenChromeHidden,
    /// Leave the on-screen display alone.
    Never,
}

impl OsdPolicy {
    /// Whether to display the message in the current reader chrome mode.
    pub const fn should_show(self, chrome_hidden: bool) -> bool {
        match self {
            Self::Always => true,
            Self::WhenChromeHidden => chrome_hidden,
            Self::Never => false,
        }
    }
}

/// Input schemes: NeeView 46.3's command-table presets and Leafturn's own.
///
/// `TypeA`, `TypeB` and `TypeC` are NeeView's. `Modern`, `Vim` and `Mpv` are
/// Leafturn's: they start from Type A's keys and clicks, then replace the keys
/// their conventions claim. See [`InputScheme::is_neeview`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum InputScheme {
    /// Click to turn and wheel to scroll, the upstream default.
    #[default]
    TypeA,
    /// Wheel to turn and right-click for the context menu.
    TypeB,
    /// Left or right click to turn and wheel to pan.
    TypeC,
    /// A desktop image reader: Space turns pages and Ctrl and the wheel zoom.
    Modern,
    /// Vi-style keys: `h` and `l` turn, `j` and `k` pan, `g` and `G` jump.
    Vim,
    /// mpv-style keys: Space turns, `.` and `,` step, Backspace resets the
    /// view and `f` is fullscreen.
    Mpv,
}

/// One upstream name for a registered action and that name's preset defaults.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LegacyBinding {
    /// Name in upstream settings and traces.
    pub name: &'static str,
    /// Type A keyboard and mouse bindings, comma-separated.
    pub shortcut: &'static str,
    /// Comma-separated touch areas.
    pub touch: &'static str,
    /// Mouse-gesture direction sequence.
    pub mouse_gesture: &'static str,
    /// Upstream parameter discriminator, where one exists.
    pub parameter_type: Option<&'static str>,
    /// Upstream name that owns the shared parameter, if any.
    pub parameter_owner: Option<&'static str>,
    /// Upstream default for showing a message after execution.
    pub show_message: bool,
    /// Type B shortcut override. An empty override clears the shortcut.
    pub type_b: Option<&'static str>,
    /// Type C shortcut override.
    pub type_c: Option<&'static str>,
    /// Comma-separated upstream tokens that Leafturn leaves out of every
    /// preset, because a native command owns them.
    pub reader_drop: &'static str,
    /// Parameter supplied by the alias or its preset, if needed.
    pub argument: Option<Argument>,
}

impl LegacyBinding {
    /// Shortcut for the selected upstream input scheme, before read-order swapping.
    /// The left-to-right preset swaps paired shortcuts and mouse gestures, then
    /// exchanges WheelUp and WheelDown inside the swapped shortcuts. Touch
    /// sequences stay with their original commands.
    pub const fn preset_shortcut(self, scheme: InputScheme) -> &'static str {
        match scheme {
            InputScheme::TypeB if let Some(shortcut) = self.type_b => shortcut,
            InputScheme::TypeC if let Some(shortcut) = self.type_c => shortcut,
            _ => self.shortcut,
        }
    }
}

/// Metadata for one action in the Phase 1 registry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CommandSpec {
    /// Stable identity shared by bindings, replay and the palette.
    pub id: CommandId,
    /// Default English palette title.
    pub title: &'static str,
    /// Mutually paired command in the NeeView read-order preset.
    pub pair: Option<CommandId>,
    /// Upstream spellings and their binding metadata.
    pub legacy: &'static [LegacyBinding],
    /// Parameter required or supplied by this action.
    pub parameters: ParameterSchema,
    /// State required for execution.
    pub availability: Availability,
    /// Fact displayed as a checkmark.
    pub checked_state: Checked,
    /// Reader message policy.
    pub osd: OsdPolicy,
    /// Leafturn's own bindings, comma-separated: triggers, and key sequences
    /// whose chords are separated by spaces.
    native_shortcut: Option<&'static str>,
}

impl CommandId {
    /// Whether holding the shortcut repeats the command. A held arrow keeps
    /// turning, scrolling, panning and zooming; a held toggle or jump runs
    /// once, as NeeView's commands do not see key repeats at all.
    pub const fn repeats_when_held(self) -> bool {
        matches!(
            self,
            Self::PreviousPage
                | Self::NextPage
                | Self::PageLeft
                | Self::PageRight
                | Self::PreviousOnePage
                | Self::NextOnePage
                | Self::PreviousScrollPage
                | Self::NextScrollPage
                | Self::PanView
                | Self::ZoomIn
                | Self::ZoomOut
                | Self::LoupeScaleUp
                | Self::LoupeScaleDown
                | Self::SceneOrbitLeft
                | Self::SceneOrbitRight
                | Self::SceneOrbitUp
                | Self::SceneOrbitDown
                | Self::ScenePanLeft
                | Self::ScenePanRight
                | Self::ScenePanUp
                | Self::ScenePanDown
                | Self::SceneZoomIn
                | Self::SceneZoomOut
        )
    }
}

impl CommandSpec {
    /// The NeeView command this action is, one to one: its only upstream
    /// spelling that fixes no argument. `None` for an action NeeView spreads
    /// over several commands (`view.pan`, `reading.order.set`) or lacks
    /// (`app.palette`).
    pub fn upstream(&self) -> Option<&'static str> {
        let mut unfixed = self
            .legacy
            .iter()
            .filter(|binding| binding.argument.is_none());
        let only = unfixed.next()?;
        unfixed.next().is_none().then_some(only.name)
    }

    /// The NeeView text key of [`Self::upstream`]'s display name, as
    /// `CommandElement` forms it: the command's class name.
    pub fn upstream_title_key(&self) -> Option<String> {
        self.upstream().map(|name| format!("{name}Command"))
    }

    /// Every upstream name the palette can use to find this action.
    pub fn aliases(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.legacy
            .iter()
            .map(|binding| binding.name)
            .chain(RetiredAlias::ALL.iter().filter_map(|alias| {
                self.legacy
                    .iter()
                    .any(|binding| Some(binding.name) == alias.successor)
                    .then_some(alias.name)
            }))
    }

    /// Whether the action can be offered in the current reader state.
    /// Use an invocation to also check an explicit argument.
    pub fn enabled(&self, state: &ReaderState) -> Result<(), DisabledReason> {
        self.availability.enabled(state, self.default_argument())
    }

    /// The action's checkmark for its default argument, if one applies.
    pub fn checked(&self, state: &ReaderState) -> Option<bool> {
        self.checked_state.checked(state, self.default_argument())
    }

    /// Validate the argument and form an invocation for the feature dispatcher.
    pub fn invocation(&self, argument: Option<Argument>) -> Result<Invocation, ArgumentError> {
        Ok(Invocation {
            id: self.id,
            argument: self.parameters.resolve(argument)?,
        })
    }

    const fn default_argument(&self) -> Option<Argument> {
        match self.parameters {
            ParameterSchema::Optional(argument) => Some(argument),
            _ => None,
        }
    }
}

/// A registered action with a schema-checked argument.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Invocation {
    id: CommandId,
    argument: Option<Argument>,
}

impl Invocation {
    /// Action to dispatch.
    pub const fn id(self) -> CommandId {
        self.id
    }

    /// Effective argument, including the registry or binding default.
    pub const fn argument(self) -> Option<Argument> {
        self.argument
    }

    /// Whether the action with this argument can run in the current reader state.
    pub fn enabled(self, state: &ReaderState) -> Result<(), DisabledReason> {
        self.id.spec().availability.enabled(state, self.argument)
    }

    /// The action's checkmark for this argument, if one applies.
    pub fn checked(self, state: &ReaderState) -> Option<bool> {
        self.id.spec().checked_state.checked(state, self.argument)
    }
}
