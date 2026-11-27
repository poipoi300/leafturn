//! Names written by NeeView 46.3 to settings and traces.
//!
//! Colon numbers and retired aliases follow CommandNameSource.cs,
//! CommandTable.cs and UserSettingValidator.cs (MIT, commit 686a433).

use std::num::NonZeroI32;

use crate::{Argument, ArgumentError, CommandId, Invocation, LegacyBinding};

/// A nonzero clone number in a NeeView saved name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CloneNumber(NonZeroI32);

impl CloneNumber {
    /// The numeric suffix. NeeView creates positive numbers and reads signed ones.
    pub const fn get(self) -> i32 {
        self.0.get()
    }
}

/// Milestone that owns a named action outside Phase 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeferredPhase {
    /// Phase 2 library beta.
    Library,
    /// Phase 3 plugins, scripting and media.
    Extensibility,
}

/// A known NeeView name with no executable Phase 1 action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    /// Work owned by a later milestone.
    Deferred(DeferredPhase),
    /// Superseded by OS-level window switching.
    OsWindowSwitching,
    /// Superseded by Leafturn's pointer-accessible tap zones.
    TouchEmulationSuperseded,
    /// An old name that NeeView drops.
    RetiredWithoutSuccessor,
    /// An old name whose documented successor is absent from the upstream table.
    MissingUpstreamSuccessor,
}

/// A retired spelling found in an older NeeView profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetiredAlias {
    /// The original spelling.
    pub name: &'static str,
    /// The successor named by NeeView, if any.
    pub successor: Option<&'static str>,
}

impl RetiredAlias {
    /// The complete set of retired NeeView aliases.
    pub const ALL: &'static [Self] = &[
        Self {
            name: "AutoScrollOn",
            successor: Some("ToggleAutoScroll"),
        },
        Self {
            name: "ToggleVisibleThumbnailList",
            successor: Some("ToggleVisibleFilmStrip"),
        },
        Self {
            name: "ToggleHideThumbnailList",
            successor: Some("ToggleHideFilmStrip"),
        },
        Self {
            name: "ToggleVisibleTitleBar",
            successor: None,
        },
        Self {
            name: "ToggleVisiblePagemarkList",
            successor: Some("ToggleVisiblePlaylist"),
        },
        Self {
            name: "TogglePagemark",
            successor: Some("TogglePlaylistMark"),
        },
        Self {
            name: "PrevPagemark",
            successor: Some("PrevPlaylistItem"),
        },
        Self {
            name: "NextPagemark",
            successor: Some("NextPlaylistItem"),
        },
        Self {
            name: "PrevPagemarkInBook",
            successor: Some("PrevPlaylistItemInBook"),
        },
        Self {
            name: "NextPagemarkInBook",
            successor: Some("NextPlaylistItemInBook"),
        },
        Self {
            name: "TogglePermitFileCommand",
            successor: Some("TogglePermitFile"),
        },
        Self {
            name: "FocusPrevAppCommand",
            successor: Some("FocusPrevApp"),
        },
        Self {
            name: "FocusNextAppCommand",
            successor: Some("FocusNextApp"),
        },
    ];
}

/// A recognized built-in name after alias resolution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LegacyName<'a> {
    /// An action in the Phase 1 registry.
    Registered {
        /// Canonical Leafturn ID.
        id: CommandId,
        /// Upstream name, binding and any argument implied by that name.
        binding: &'static LegacyBinding,
    },
    /// A known name without a Phase 1 action.
    Disposed {
        /// Upstream name after following any retired alias.
        name: &'a str,
        /// Why this name has no Phase 1 action.
        disposition: Disposition,
    },
}

/// Event script names reserved by NeeView.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScriptEvent {
    /// Application start.
    Startup,
    /// Successful book open.
    BookLoaded,
    /// Visible page change.
    PageChanged,
    /// Attempted turn beyond a page boundary.
    PageEnd,
    /// Window state change.
    WindowStateChanged,
}

impl ScriptEvent {
    /// Every event, in `ScriptCommandSource.cs` order.
    pub const ALL: [Self; 5] = [
        Self::Startup,
        Self::BookLoaded,
        Self::PageChanged,
        Self::PageEnd,
        Self::WindowStateChanged,
    ];

    /// The case-sensitive file stem of the script that handles this event.
    pub const fn stem(self) -> &'static str {
        match self {
            Self::Startup => "OnStartup",
            Self::BookLoaded => "OnBookLoaded",
            Self::PageChanged => "OnPageChanged",
            Self::PageEnd => "OnPageEnd",
            Self::WindowStateChanged => "OnWindowStateChanged",
        }
    }

    fn from_stem(stem: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|event| event.stem() == stem)
    }
}

/// Script command metadata. The stem is the case-sensitive saved name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ScriptReference<'a> {
    /// File name without the extension.
    pub stem: &'a str,
    /// Reserved event, if this script runs in response to one.
    pub event: Option<ScriptEvent>,
    /// Number of this script instance, if cloned.
    pub clone: Option<CloneNumber>,
}

/// Successful decoding of a name found in a NeeView binding or trace.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LegacyResolution<'a> {
    /// The empty binding slot.
    Unbound,
    /// A recognized built-in name.
    Command {
        /// Canonical action or known disposition.
        base: LegacyName<'a>,
        /// Clone metadata, if this name denotes a clone.
        clone: Option<CloneNumber>,
        /// Original retired spelling, if an alias was followed.
        retired: Option<&'static RetiredAlias>,
    },
    /// A script name. Phase 1 retains this metadata for replay.
    Script(ScriptReference<'a>),
}

impl LegacyResolution<'_> {
    /// Turn a registered upstream name into a parameter-checked invocation.
    /// An explicit parameter overrides a preset default.
    pub fn invocation(
        self,
        argument: Option<Argument>,
    ) -> Result<Option<Invocation>, ArgumentError> {
        let Self::Command {
            base: LegacyName::Registered { id, binding },
            clone: None,
            ..
        } = self
        else {
            return Ok(None);
        };
        id.spec()
            .invocation(argument.or(binding.argument))
            .map(Some)
    }
}

/// Why a spelling could not be decoded as a known NeeView name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameError {
    /// Neither a registered name, an inventoried name nor a script spelling.
    Unknown,
    /// A colon suffix was malformed or out of range.
    InvalidCloneNumber,
    /// The named action cannot be cloned upstream.
    NotCloneable,
    /// A script name must contain a valid file stem.
    InvalidScriptStem,
}

/// Resolve an upstream spelling for replay or import without touching the filesystem.
pub fn resolve_neeview(name: &str) -> Result<LegacyResolution<'_>, NameError> {
    if name.is_empty() {
        return Ok(LegacyResolution::Unbound);
    }

    let mut parts = name.split(':');
    let (base, clone) = match (parts.next(), parts.next(), parts.next()) {
        (Some(base), Some(digits), None) => {
            let number = digits
                .trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b')
                .parse()
                .map_err(|_| NameError::InvalidCloneNumber)?;
            (base, NonZeroI32::new(number).map(CloneNumber))
        }
        _ => (name, None),
    };

    if let Some(stem) = base.strip_prefix("Script_") {
        if stem.trim_end_matches([' ', '.']).is_empty()
            || stem.chars().any(|c| c < ' ' || "<>:\"/\\|?*".contains(c))
        {
            return Err(NameError::InvalidScriptStem);
        }
        let event = ScriptEvent::from_stem(stem);
        if event.is_some() && clone.is_some() {
            return Err(NameError::NotCloneable);
        }
        return Ok(LegacyResolution::Script(ScriptReference {
            stem,
            event,
            clone,
        }));
    }

    let retired = RetiredAlias::ALL.iter().find(|alias| alias.name == base);
    let base = match retired {
        Some(alias) => match alias.successor {
            Some(name) => builtin(name).unwrap_or(LegacyName::Disposed {
                name,
                disposition: Disposition::MissingUpstreamSuccessor,
            }),
            None => LegacyName::Disposed {
                name: alias.name,
                disposition: Disposition::RetiredWithoutSuccessor,
            },
        },
        None => builtin(base).ok_or(NameError::Unknown)?,
    };

    if clone.is_some()
        && matches!(
            base,
            LegacyName::Disposed {
                name: "ExportImageAs",
                ..
            }
        )
    {
        return Err(NameError::NotCloneable);
    }
    Ok(LegacyResolution::Command {
        base,
        clone,
        retired,
    })
}

fn builtin(name: &str) -> Option<LegacyName<'_>> {
    for command in CommandId::all() {
        if let Some(binding) = command.legacy.iter().find(|binding| binding.name == name) {
            return Some(LegacyName::Registered {
                id: command.id,
                binding,
            });
        }
    }
    Some(LegacyName::Disposed {
        name,
        disposition: disposition(name)?,
    })
}

// Names outside the Phase 1 manifest stay explicit so an unknown spelling
// cannot silently acquire a deferred disposition.
fn disposition(name: &str) -> Option<Disposition> {
    use DeferredPhase::{Extensibility, Library};
    use Disposition::*;

    Some(match name {
        "FocusNextApp" | "FocusPrevApp" => OsWindowSwitching,
        "TouchEmulate" => TouchEmulationSuperseded,
        "ClearHistory"
        | "ClearHistoryInPlace"
        | "CopyBook"
        | "CopyBookToFolderAs"
        | "CopyFile"
        | "CopyImage"
        | "CopyToFolderAs"
        | "CutBook"
        | "CutFile"
        | "DeleteBook"
        | "DeleteFile"
        | "ExportBackup"
        | "FocusBookmarkList"
        | "FocusBookmarkSearchBox"
        | "FocusFolderSearchBox"
        | "FocusHistorySearchBox"
        | "FocusPageListSearchBox"
        | "HelpCommandList"
        | "HelpMainMenu"
        | "HelpScript"
        | "HelpSearchOption"
        | "ImportBackup"
        | "JumpRandomPage"
        | "LoadRecentBook"
        | "LoupeOff"
        | "LoupeOn"
        | "LoupeScaleDown"
        | "LoupeScaleUp"
        | "MoveBookToFolderAs"
        | "MoveToChildBook"
        | "MoveToFolderAs"
        | "NextBookHistory"
        | "NextFolderPage"
        | "NextHistory"
        | "NextHistoryPage"
        | "NextPlaylist"
        | "NextPlaylistItem"
        | "NextPlaylistItemInBook"
        | "NextSizePage"
        | "OpenBookExplorer"
        | "OpenBookExternalAppAs"
        | "OpenContextMenu"
        | "OpenExplorer"
        | "OpenExternalApp"
        | "OpenExternalAppAs"
        | "OpenSettingFilesFolder"
        | "OpenVersionWindow"
        | "Paste"
        | "PrevBookHistory"
        | "PrevFolderPage"
        | "PrevHistory"
        | "PrevHistoryPage"
        | "PrevPlaylist"
        | "PrevPlaylistItem"
        | "PrevPlaylistItemInBook"
        | "PrevSizePage"
        | "RandomBook"
        | "RegisterBookmark"
        | "ReloadSetting"
        | "RemoveUnlinkedHistory"
        | "RenameBook"
        | "SaveSetting"
        | "SelectArchiver"
        | "SetBackgroundCheck"
        | "SetBackgroundCheckDark"
        | "SetBackgroundCustom"
        | "SetBookOrderByEntryTimeA"
        | "SetBookOrderByEntryTimeD"
        | "SetBookOrderByFileNameA"
        | "SetBookOrderByFileNameD"
        | "SetBookOrderByFileTypeA"
        | "SetBookOrderByFileTypeD"
        | "SetBookOrderByPathA"
        | "SetBookOrderByPathD"
        | "SetBookOrderByRandom"
        | "SetBookOrderBySizeA"
        | "SetBookOrderBySizeD"
        | "SetBookOrderByTimeStampA"
        | "SetBookOrderByTimeStampD"
        | "SetDefaultPageSetting"
        | "SetPageOrientationHorizontal"
        | "SetPageOrientationVertical"
        | "SetSortModeEntryDescending"
        | "SetSortModeFileNameDescending"
        | "SetSortModeRandom"
        | "SetSortModeSize"
        | "SetSortModeSizeDescending"
        | "SetSortModeTimeStamp"
        | "SetSortModeTimeStampDescending"
        | "ShowHiddenPanels"
        | "StretchWindow"
        | "ToggleAutoScroll"
        | "ToggleBackground"
        | "ToggleBookLock"
        | "ToggleBookOrder"
        | "ToggleFullDesktop"
        | "ToggleHideLeftPanel"
        | "ToggleHideMenu"
        | "ToggleHidePageSlider"
        | "ToggleHidePanel"
        | "ToggleHideRightPanel"
        | "ToggleHoverScroll"
        | "ToggleIsAutoRotateForcedLeft"
        | "ToggleIsAutoRotateForcedRight"
        | "ToggleIsAutoRotateLeft"
        | "ToggleIsAutoRotateRight"
        | "ToggleIsLoupe"
        | "ToggleIsPanorama"
        | "ToggleIsRecursiveFolder"
        | "ToggleIsSupportedSingleFirstPage"
        | "ToggleIsSupportedSingleLastPage"
        | "ToggleMainViewFloating"
        | "TogglePageModeReverse"
        | "TogglePageOrientation"
        | "TogglePermitFile"
        | "TogglePlaylistItem"
        | "ToggleSlideShow"
        | "ToggleStretchAllowScaleDown"
        | "ToggleStretchAllowScaleUp"
        | "ToggleStretchModeReverse"
        | "ToggleTopmost"
        | "ToggleVisibleAddressBar"
        | "ToggleVisibleBookmarkList"
        | "ToggleVisibleBookshelf"
        | "ToggleVisibleContentsTree"
        | "ToggleVisibleEffectInfo"
        | "ToggleVisibleFileInfo"
        | "ToggleVisibleFoldersTree"
        | "ToggleVisibleNavigator"
        | "ToggleVisiblePlaylist"
        | "ToggleVisibleSideBar"
        | "ToggleWindowMinimize"
        | "ViewBaseScaleDown"
        | "ViewBaseScaleUp"
        | "ViewFlipHorizontalOff"
        | "ViewFlipHorizontalOn"
        | "ViewFlipVerticalOff"
        | "ViewFlipVerticalOn"
        | "ViewPresetScroll"
        | "ViewScrollNTypeDown"
        | "ViewScrollNTypeUp" => Deferred(Library),
        "CancelScript"
        | "ExportBookAs"
        | "ExportImage"
        | "ExportImageAs"
        | "NextEffectProfile"
        | "NextMediaPosition"
        | "OpenConsole"
        | "OpenScriptsFolder"
        | "PrevEffectProfile"
        | "PrevMediaPosition"
        | "Print"
        | "SetEffectProfile"
        | "ToggleCustomSize"
        | "ToggleEffect"
        | "ToggleGrid"
        | "ToggleMediaPlay"
        | "ToggleNearestNeighbor"
        | "ToggleResizeFilter"
        | "ToggleTrim" => Deferred(Extensibility),
        _ => return None,
    })
}
