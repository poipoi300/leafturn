//! Evidence for the published command roster and NeeView compatibility table.

use std::collections::{BTreeMap, BTreeSet};

use lt_command::{
    Argument, ArgumentError, ArgumentKind, Availability, Background, BookState, Checked, CommandId,
    DeferredPhase, Direction, DisabledReason, Disposition, InputScheme, LegacyName,
    LegacyResolution, LineBreakStop, NameError, OsdPolicy, PageReadOrder, ParameterSchema, Preset,
    ReaderState, RetiredAlias, ScriptEvent, ScrollPattern, Stretch, ToggleMode, TurnDirection,
    WindowState, resolve_neeview,
};
use lt_core::{
    book_setting::{PageMode, ReadOrder},
    stretch::StretchCycle as Cycle,
};
use toml::{Table, Value};

fn ledger() -> Table {
    include_str!("../../../../ledger/neeview-46.3.toml")
        .parse()
        .unwrap()
}

fn command_rows(ledger: &Table) -> BTreeMap<&str, &Table> {
    ledger["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| {
            let id = row["id"].as_str().unwrap();
            (id.starts_with("cmd.") || id.starts_with("cmdalias."))
                .then(|| (id, row["defaults"].as_table().unwrap()))
        })
        .collect()
}

#[test]
fn page_sort_commands_expose_entry_and_both_filename_directions() {
    for (name, command) in [
        ("ToggleSortMode", CommandId::TogglePageSort),
        ("SetSortModeEntry", CommandId::SortPagesByEntry),
        ("SetSortModeFileName", CommandId::SortPagesByName),
        (
            "SetSortModeFileNameDescending",
            CommandId::SortPagesByNameDescending,
        ),
    ] {
        assert!(matches!(
            resolve_neeview(name).unwrap(),
            LegacyResolution::Command { base: LegacyName::Registered { id, .. }, .. }
                if id == command
        ));
    }
    for name in [
        "SetSortModeTimeStamp",
        "SetSortModeTimeStampDescending",
        "SetSortModeSize",
        "SetSortModeSizeDescending",
        "SetSortModeEntryDescending",
        "SetSortModeRandom",
    ] {
        assert!(matches!(
            resolve_neeview(name).unwrap(),
            LegacyResolution::Command {
                base: LegacyName::Disposed { .. },
                ..
            }
        ));
    }
}

#[test]
fn wave_b_view_commands_publish_parameters_labels_and_shortcuts() {
    use CommandId::*;
    let english = lt_i18n::Localizer::new(lt_i18n::Language::English);
    for id in [
        CyclePageModeReverse,
        ToggleSingleLastPage,
        ResetPageSettings,
        CycleStretchReverse,
        ToggleStretchEnlarge,
        ToggleStretchReduce,
        BaseScaleUp,
        BaseScaleDown,
    ] {
        let key = id.spec().upstream_title_key().unwrap();
        assert!(!english.neeview(&key, &[]).unwrap().is_empty());
    }
    for preset in Preset::ALL {
        let triggers = CycleStretchReverse.spec().preset_shortcuts(preset);
        assert_eq!(triggers.len(), 1);
        assert_eq!(triggers[0].trigger, "LeftButton+WheelUp");
    }

    let mut state = ReaderState::default();
    assert_eq!(
        ToggleStretchEnlarge.spec().enabled(&state),
        Err(DisabledReason::NoWindow)
    );
    state.window = Some(WindowState {
        stretch_enlarge: true,
        ..WindowState::default()
    });
    state.loading = true;
    assert_eq!(
        ToggleStretchEnlarge.spec().enabled(&state),
        Err(DisabledReason::Loading)
    );
    state.loading = false;
    assert_eq!(ToggleStretchEnlarge.spec().enabled(&state), Ok(()));
    assert_eq!(ToggleStretchEnlarge.spec().checked(&state), Some(true));
    assert_eq!(ToggleStretchReduce.spec().checked(&state), Some(false));

    state.book = Some(BookState::default());
    assert_eq!(
        ToggleSingleLastPage.spec().enabled(&state),
        Err(DisabledReason::RequiresFacingPages)
    );
    let book = state.book.as_mut().unwrap();
    book.settings.page_mode = PageMode::WidePage;
    book.settings.single_last_page = true;
    assert_eq!(ToggleSingleLastPage.spec().enabled(&state), Ok(()));
    assert_eq!(ToggleSingleLastPage.spec().checked(&state), Some(true));
}

#[test]
fn neeview_command_names_resolve_or_have_an_explicit_disposition() {
    let ledger = ledger();
    let rows = command_rows(&ledger);
    assert_eq!(rows.len(), 245);

    let mut aliases = BTreeSet::new();
    for (&id, row) in &rows {
        if let Some(name) = id.strip_prefix("cmdalias.") {
            aliases.insert(name);
            let LegacyResolution::Command {
                base,
                clone: None,
                retired: Some(alias),
            } = resolve_neeview(name).unwrap()
            else {
                panic!("{id} did not retain the retired spelling");
            };
            assert_eq!(alias.name, name);
            assert_eq!(alias.successor, row.get("to").and_then(Value::as_str));
            if let Some(target) = alias.successor
                && row["target_registered"].as_bool() == Some(true)
            {
                let LegacyResolution::Command { base: expected, .. } =
                    resolve_neeview(target).unwrap()
                else {
                    panic!("the replacement for {id} did not resolve");
                };
                assert_eq!(base, expected, "{id}");
            } else {
                assert_eq!(
                    base,
                    LegacyName::Disposed {
                        name: alias.successor.unwrap_or(name),
                        disposition: if alias.successor.is_some() {
                            Disposition::MissingUpstreamSuccessor
                        } else {
                            Disposition::RetiredWithoutSuccessor
                        },
                    },
                    "{id}",
                );
            }
            continue;
        }

        match id {
            "cmd.None" => {
                let unbound = resolve_neeview(row["name"].as_str().unwrap()).unwrap();
                assert_eq!(unbound, LegacyResolution::Unbound);
                assert_eq!(unbound.invocation(None).unwrap(), None);
            }
            "cmd.{Name}:{N}" => {
                assert_eq!(row["separator"].as_str(), Some(":"));
                let legacy = resolve_neeview("CopyToFolderAs:3").unwrap();
                let LegacyResolution::Command {
                    base:
                        LegacyName::Disposed {
                            name: "CopyToFolderAs",
                            ..
                        },
                    clone: Some(number),
                    ..
                } = legacy
                else {
                    panic!("clone suffix was not preserved");
                };
                assert_eq!(number.get(), 3);
                assert_eq!(legacy.invocation(None).unwrap(), None);
            }
            "cmd.Script_{FileName}" => {
                let name = format!("{}読書 Notes.v2:12", row["prefix"].as_str().unwrap());
                let legacy = resolve_neeview(&name).unwrap();
                let LegacyResolution::Script(script) = legacy else {
                    panic!("script reference was not preserved");
                };
                assert_eq!(script.stem, "読書 Notes.v2");
                assert_eq!(script.event, None);
                assert_eq!(script.clone.unwrap().get(), 12);
                assert_eq!(legacy.invocation(None).unwrap(), None);
            }
            _ if id.starts_with("cmd.Script_") => {
                let stem = row["event"].as_str().unwrap();
                let name = id.strip_prefix("cmd.").unwrap();
                let LegacyResolution::Script(script) = resolve_neeview(name).unwrap() else {
                    panic!("{id} did not resolve to event metadata");
                };
                assert_eq!(script.stem, stem);
                let expected = match stem {
                    "OnStartup" => ScriptEvent::Startup,
                    "OnBookLoaded" => ScriptEvent::BookLoaded,
                    "OnPageChanged" => ScriptEvent::PageChanged,
                    "OnPageEnd" => ScriptEvent::PageEnd,
                    "OnWindowStateChanged" => ScriptEvent::WindowStateChanged,
                    _ => panic!("unexpected script event {stem}"),
                };
                assert_eq!(script.event, Some(expected));
                assert_eq!(expected.stem(), stem);
                assert!(ScriptEvent::ALL.contains(&expected));
                assert_eq!(script.clone, None);
                assert_eq!(
                    resolve_neeview(&format!("{name}:1")),
                    Err(NameError::NotCloneable)
                );
            }
            _ => {
                let name = row["name"].as_str().unwrap();
                let LegacyResolution::Command {
                    base,
                    clone: None,
                    retired: None,
                } = resolve_neeview(name).unwrap()
                else {
                    panic!("{id} is missing from the compatibility inventory");
                };
                match base {
                    LegacyName::Registered { id, binding } => {
                        assert_eq!(binding.name, name);
                        assert!(id.spec().aliases().any(|alias| alias == name));
                    }
                    LegacyName::Disposed {
                        name: canonical,
                        disposition,
                    } => {
                        assert_eq!(canonical, name);
                        assert!(matches!(
                            disposition,
                            Disposition::Deferred(_)
                                | Disposition::OsWindowSwitching
                                | Disposition::TouchEmulationSuperseded
                        ));
                    }
                }
            }
        }
    }
    assert_eq!(
        aliases,
        RetiredAlias::ALL.iter().map(|alias| alias.name).collect()
    );
}

#[test]
fn replay_preserves_alias_arguments_and_distinguishes_metadata() {
    use NameError::*;

    let filmstrip = resolve_neeview("ToggleVisibleThumbnailList").unwrap();
    assert_eq!(
        filmstrip.invocation(None).unwrap().unwrap().id(),
        CommandId::ToggleFilmstrip
    );
    assert!(
        CommandId::ToggleFilmstrip
            .spec()
            .aliases()
            .any(|name| name == "ToggleVisibleThumbnailList")
    );
    let clone = resolve_neeview("ToggleVisibleThumbnailList:-1").unwrap();
    assert!(matches!(
        clone,
        LegacyResolution::Command {
            base: LegacyName::Registered { id: CommandId::ToggleFilmstrip, .. },
            clone: Some(number),
            retired: Some(alias),
        } if number.get() == -1 && alias.name == "ToggleVisibleThumbnailList"
    ));
    assert_eq!(clone.invocation(None).unwrap(), None);
    assert_eq!(resolve_neeview("NextPage:0"), resolve_neeview("NextPage"));
    assert!(matches!(
        resolve_neeview("NextPage: \x0b+2147483647\t").unwrap(),
        LegacyResolution::Command { clone: Some(number), .. } if number.get() == i32::MAX
    ));
    for name in ["NextPage:", "NextPage:x", "NextPage:2147483648"] {
        assert_eq!(resolve_neeview(name), Err(InvalidCloneNumber), "{name}");
    }
    for name in [
        "Nextpage",
        "NextPage.1",
        "NextPage:1:2",
        "None",
        "NeverACommand",
    ] {
        assert_eq!(resolve_neeview(name), Err(Unknown), "{name}");
    }
    for name in [
        "Script_",
        "Script_..",
        "Script_.. ",
        "Script_...",
        "Script_ ",
        "Script_a/b",
        "Script_a\\b",
        "Script_x\x00",
    ] {
        assert_eq!(resolve_neeview(name), Err(InvalidScriptStem), "{name}");
    }
    assert!(matches!(
        resolve_neeview("Script_Chapters..:2").unwrap(),
        LegacyResolution::Script(script) if script.stem == "Chapters.."
    ));
    assert_eq!(resolve_neeview("ExportImageAs:1"), Err(NotCloneable));
    for (name, disposition) in [
        (
            "ToggleAutoScroll",
            Disposition::Deferred(DeferredPhase::Library),
        ),
        (
            "ToggleMediaPlay",
            Disposition::Deferred(DeferredPhase::Extensibility),
        ),
        ("FocusPrevAppCommand", Disposition::OsWindowSwitching),
        ("TouchEmulate", Disposition::TouchEmulationSuperseded),
    ] {
        let reference = resolve_neeview(name).unwrap();
        assert!(matches!(
            reference,
            LegacyResolution::Command {
                base: LegacyName::Disposed { disposition: d, .. },
                ..
            } if d == disposition
        ));
        assert_eq!(reference.invocation(None).unwrap(), None);
    }
    let fullscreen = resolve_neeview("SetFullScreen")
        .unwrap()
        .invocation(None)
        .unwrap()
        .unwrap();
    assert_eq!(fullscreen.id(), CommandId::Fullscreen);
    assert_eq!(
        fullscreen.argument(),
        Some(Argument::Toggle(ToggleMode::On))
    );
    let color = resolve_neeview("SetBackgroundWhite")
        .unwrap()
        .invocation(None)
        .unwrap()
        .unwrap();
    assert_eq!(color.id(), CommandId::SetBackground);
    assert_eq!(
        color.argument(),
        Some(Argument::Background(Background::White))
    );
}

fn published_roster() -> Vec<(&'static str, Vec<&'static str>)> {
    include_str!("../../../../docs/rfcs/0001-command-ids.md")
        .lines()
        .filter_map(|line| {
            let (id, aliases) = line.strip_prefix("| `")?.split_once("` | ")?;
            let aliases = aliases
                .strip_suffix(" |")
                .unwrap()
                .split(", ")
                .filter_map(|alias| {
                    alias
                        .strip_prefix('`')
                        .map(|alias| alias.trim_end_matches('`'))
                })
                .collect();
            Some((id, aliases))
        })
        .collect()
}

#[test]
fn reading_command_roster_uses_unique_typed_ids() {
    let published = published_roster();
    let roster = CommandId::all();
    assert_eq!(published.len(), 104);
    assert_eq!(roster.len(), published.len());

    let ledger = ledger();
    let rows = command_rows(&ledger);
    let available = ReaderState {
        book: Some(BookState {
            page_count: 3,
            can_turn_next: true,
            can_turn_previous: true,
            has_previous_book: true,
            has_next_book: true,
            has_parent: true,
            can_bookmark: true,
            can_playlist: true,
            has_playlist_marks: true,
            loupe_active: true,
            slideshow_playing: true,
            ..BookState::default()
        }),
        window: Some(WindowState {
            filmstrip_visible: true,
            slider_visible: true,
            ..WindowState::default()
        }),
        effect_profiles: vec![0],
        ..ReaderState::default()
    };
    let mut available_facing = available.clone();
    available_facing.book.as_mut().unwrap().settings.page_mode = PageMode::WidePage;
    let empty = ReaderState::default();
    let mut ids = BTreeSet::new();
    let mut aliases = BTreeSet::new();
    let mut shortcuts = BTreeMap::new();
    for ((dotted, names), spec) in published.into_iter().zip(roster) {
        assert!(ids.insert(spec.id));
        assert_eq!(spec.id.spec(), spec);
        assert_eq!(spec.id.as_str(), dotted);
        assert_eq!(spec.id.to_string(), dotted);
        assert_eq!(CommandId::from_dotted(dotted), Some(spec.id));
        assert!(dotted.split('.').count() > 1);
        assert!(
            dotted.split('.').all(|part| !part.is_empty()
                && part.bytes().all(|c| c.is_ascii_lowercase() || c == b'-'))
        );
        assert!(!spec.title.is_empty());
        assert_eq!(
            spec.legacy
                .iter()
                .map(|binding| binding.name)
                .collect::<Vec<_>>(),
            names
        );

        let state = if spec.availability == Availability::PageMode(PageMode::WidePage) {
            &available_facing
        } else {
            &available
        };
        assert_eq!(spec.enabled(state), Ok(()), "{dotted}");
        assert_eq!(
            spec.enabled(&empty),
            match spec.availability {
                Availability::Always => Ok(()),
                Availability::Window
                | Availability::ReadyWindow
                | Availability::Fullscreen
                | Availability::Filmstrip
                | Availability::Slider
                | Availability::EffectProfile => Err(DisabledReason::NoWindow),
                _ => Err(DisabledReason::NoBook),
            },
            "{dotted}"
        );
        assert_eq!(spec.checked(&empty), None, "{dotted}");
        assert_eq!(
            spec.checked(state).is_some(),
            !matches!(
                spec.checked_state,
                Checked::None
                    | Checked::Background
                    | Checked::ReadOrder
                    | Checked::StripOrientation
            ),
            "{dotted}"
        );

        for shortcut in spec.preset_shortcuts(Preset::default()) {
            assert_eq!(
                shortcuts.insert(shortcut.trigger.clone(), spec.id),
                None,
                "{}",
                shortcut.trigger
            );
            assert!(spec.invocation(shortcut.argument).is_ok(), "{dotted}");
        }

        for source in spec.legacy {
            assert!(aliases.insert(source.name));
            let row = rows[format!("cmd.{}", source.name).as_str()];
            let field = |key| row.get(key).and_then(Value::as_str);
            assert_eq!(
                source.shortcut,
                field("shortcut").unwrap(),
                "{}",
                source.name
            );
            assert_eq!(source.touch, field("touch").unwrap(), "{}", source.name);
            assert_eq!(
                source.mouse_gesture,
                field("mouse_gesture").unwrap(),
                "{}",
                source.name
            );
            assert_eq!(
                Some(source.show_message),
                row["show_message"].as_bool(),
                "{}",
                source.name
            );
            assert_eq!(source.parameter_type, field("parameter"), "{}", source.name);
            assert_eq!(source.parameter_owner, field("share"), "{}", source.name);
            assert_eq!(
                source.preset_shortcut(InputScheme::TypeA),
                source.shortcut,
                "{}",
                source.name
            );
            for (scheme, key) in [
                (InputScheme::TypeB, "shortcut_TypeB"),
                (InputScheme::TypeC, "shortcut_TypeC"),
            ] {
                assert_eq!(
                    source.preset_shortcut(scheme),
                    field(key).unwrap_or(source.shortcut)
                );
            }
            assert_eq!(
                spec.pair.map(|partner| partner.spec().legacy[0].name),
                field("pair_partner"),
                "{}",
                source.name
            );
            if let Some(partner) = spec.pair {
                assert_eq!(partner.spec().pair, Some(spec.id));
            }

            let replay = resolve_neeview(source.name).unwrap();
            let invocation = replay.invocation(None);
            let argument = expected_argument(source.name, row);
            if spec.id == CommandId::JumpPage {
                assert_eq!(
                    invocation,
                    Err(ArgumentError::Missing(ArgumentKind::PageNumber))
                );
                assert_eq!(
                    spec.parameters,
                    ParameterSchema::Required(ArgumentKind::PageNumber)
                );
            } else {
                let invocation = invocation.unwrap().unwrap();
                assert_eq!(invocation.id(), spec.id);
                assert_eq!(invocation.argument(), argument, "{}", source.name);
                assert!(!matches!(spec.parameters, ParameterSchema::None) || argument.is_none());
            }
        }
    }
    assert_eq!(aliases.len(), 96);
    assert_eq!(CommandId::from_dotted("Page.Next"), None);
    assert_eq!(CommandId::from_dotted("page.next:1"), None);
    for (trigger, id) in [
        ("Left", CommandId::PageLeft),
        ("Right", CommandId::PageRight),
        ("LeftClick", CommandId::NextPage),
        ("RightClick", CommandId::PreviousPage),
        ("Home", CommandId::FirstPage),
        ("End", CommandId::LastPage),
        ("WheelDown", CommandId::NextScrollPage),
        ("WheelUp", CommandId::PreviousScrollPage),
        // Shortcut lists separate with commas, so the key keeps NeeView's name.
        ("Ctrl+OemComma", CommandId::OpenSettings),
        ("Ctrl+Shift+P", CommandId::CommandPalette),
        // Quick open goes to a book or page; the Ctrl+K family of key
        // sequences gathers the discoverability tools.
        ("Ctrl+G", CommandId::QuickOpen),
        ("Ctrl+K O", CommandId::QuickOpen),
        ("Ctrl+K I", CommandId::BindingInspector),
        ("Ctrl+K P", CommandId::CommandPalette),
        ("Ctrl+K S", CommandId::OpenSettings),
        // Leafturn's book commands, which the reader runs from the keymap.
        ("Ctrl+O", CommandId::OpenBook),
        ("Ctrl+D", CommandId::BookmarkToggle),
        ("Alt+Up", CommandId::ParentBook),
        ("Alt+PageUp", CommandId::PreviousBook),
        ("Alt+PageDown", CommandId::NextBook),
        ("F5", CommandId::ReloadBook),
        ("S", CommandId::TogglePageMode),
        // Rotation, flip, zoom and reset, which the reader runs from the
        // keymap. The plus and underscore keys come by symbol on some
        // platforms and as Shift with the base key on others.
        ("[", CommandId::RotateLeft),
        ("]", CommandId::RotateRight),
        ("V", CommandId::FlipVertical),
        ("=", CommandId::ZoomIn),
        ("Plus", CommandId::ZoomIn),
        ("Shift+=", CommandId::ZoomIn),
        ("Minus", CommandId::ZoomOut),
        ("_", CommandId::ZoomOut),
        ("Shift+Minus", CommandId::ZoomOut),
        ("Shift+R", CommandId::ResetView),
        // R reapplies the stretch mode, so Shift keeps reset apart from it.
        ("R", CommandId::RefitView),
        // NeeView gives H to the history panel and I to file info in every preset.
        ("H", CommandId::ToggleHistory),
        ("I", CommandId::ToggleFileInfo),
    ] {
        assert_eq!(shortcuts[trigger], id);
    }
    assert!(
        CommandId::all()
            .iter()
            .filter(|spec| spec.id == CommandId::FlipHorizontal)
            .all(|spec| spec.preset_shortcuts(Preset::default()).is_empty()),
        "Flip horizontally has no key, because H is the history panel's"
    );
    // Up and Down move through the page list and the settings window, so the
    // book commands that NeeView puts there give them up.
    assert!(!shortcuts.contains_key("Up") && !shortcuts.contains_key("Down"));
    assert_eq!(
        shortcuts[if cfg!(target_os = "macos") {
            "Meta+Shift+W"
        } else {
            "Ctrl+Shift+W"
        }],
        CommandId::CloseBook
    );
}

fn expected_argument(name: &str, row: &Table) -> Option<Argument> {
    use Argument::*;
    let defaults = row.get("parameter_defaults").and_then(Value::as_table);
    let value = |key| &defaults.unwrap()[key];
    let boolean = |key| value(key).as_bool().unwrap();
    let number = |key| value(key).as_float().unwrap();
    Some(match row.get("parameter").and_then(Value::as_str) {
        Some("Reversible") => Reversible(boolean("IsReverse")),
        Some("TogglePageMode") => PageModeLoop(boolean("IsLoop")),
        Some("MovePlaylistItemInBook") => {
            // The in-book moves take NeeView's defaults until the parameter
            // has a typed argument: no wrap, and the ends are not marks.
            assert!(!boolean("IsLoop") && !boolean("IsIncludeTerminal"));
            return None;
        }
        Some("Toggle" | "ToggleBookmark") => {
            assert_eq!(value("ToggleMode").as_str(), Some("Toggle"));
            Toggle(ToggleMode::Toggle)
        }
        Some("ToggleStretchMode") => StretchCycle(Cycle {
            wrap: boolean("IsLoop"),
            enabled: [
                boolean("IsEnableNone"),
                boolean("IsEnableUniform"),
                boolean("IsEnableUniformToFill"),
                boolean("IsEnableUniformToSize"),
                boolean("IsEnableUniformToVertical"),
                boolean("IsEnableUniformToHorizontal"),
            ],
        }),
        Some("StretchMode") => StretchToggle(boolean("IsToggle")),
        Some("ScrollPage") => {
            assert_eq!(value("ScrollType").as_str(), Some("NType"));
            assert_eq!(value("LineBreakStopMode").as_str(), Some("Line"));
            ScrollPage(lt_command::ScrollPage {
                reversible: boolean("IsReverse"),
                pattern: ScrollPattern::NType,
                fraction: number("Scroll"),
                end_margin: number("EndMargin"),
                stop_seconds: number("LineBreakStopTime"),
                stop_at: LineBreakStop::Line,
                pages_as_one: boolean("PagesAsOne"),
            })
        }
        Some("ViewScroll") => Pan {
            direction: match name {
                "ViewScrollUp" => Direction::Up,
                "ViewScrollDown" => Direction::Down,
                "ViewScrollLeft" => Direction::Left,
                "ViewScrollRight" => Direction::Right,
                _ => panic!("Unexpected pan command {name}"),
            },
            fraction: number("Scroll"),
            allow_cross_scroll: boolean("AllowCrossScroll"),
        },
        Some("ViewScale") => Zoom {
            fraction: number("Scale"),
            snap_to_default: boolean("IsSnapDefaultScale"),
        },
        Some("ViewRotate") => Rotate {
            degrees: i32::try_from(value("Angle").as_integer().unwrap()).unwrap(),
            stretch: boolean("IsStretch"),
        },
        Some("FocusMainView") => Focus {
            close_panels: boolean("NeedClosePanels"),
            toggle: boolean("IsToggle"),
        },
        Some("SetEffectProfile") => {
            EffectProfile(i32::try_from(value("Id").as_integer().unwrap()).unwrap())
        }
        // The command opens the dialog. Its old parameters are migrated into
        // book export settings and are no longer invocation arguments.
        Some("ExportImageAs") => return None,
        Some(other) => panic!("Unexpected upstream parameter {other}"),
        None => match name {
            "SetBookReadOrderLeft" => ReadOrder(lt_core::book_setting::ReadOrder::LeftToRight),
            "SetBookReadOrderRight" => ReadOrder(lt_core::book_setting::ReadOrder::RightToLeft),
            "SetBackgroundBlack" => Background(lt_command::Background::Black),
            "SetBackgroundWhite" => Background(lt_command::Background::White),
            "SetBackgroundAuto" => Background(lt_command::Background::Auto),
            "SetBackgroundCheck" => Background(lt_command::Background::Check),
            "SetBackgroundCheckDark" => Background(lt_command::Background::CheckDark),
            "SetBackgroundCustom" => Background(lt_command::Background::Custom),
            "SetFullScreen" => Toggle(ToggleMode::On),
            "CancelFullScreen" => Toggle(ToggleMode::Off),
            "SetPageOrientationHorizontal" => {
                StripOrientation(lt_command::StripOrientation::Horizontal)
            }
            "SetPageOrientationVertical" => {
                StripOrientation(lt_command::StripOrientation::Vertical)
            }
            _ => return None,
        },
    })
}

#[test]
fn reader_queries_explain_blocked_turns_and_show_current_settings() {
    use CommandId::*;
    let mut state = ReaderState {
        loading: true,
        ..ReaderState::default()
    };
    assert_eq!(
        NextPage.spec().enabled(&state),
        Err(DisabledReason::Loading)
    );

    state.loading = false;
    state.book = Some(BookState::default());
    assert_eq!(
        NextPage.spec().enabled(&state),
        Err(DisabledReason::NoPages)
    );
    assert_eq!(
        NextBook.spec().enabled(&state),
        Err(DisabledReason::NoAdjacentBook)
    );
    assert_eq!(
        ParentBook.spec().enabled(&state),
        Err(DisabledReason::NoParent)
    );
    state.book.as_mut().unwrap().folder_grant_denied = true;
    for id in [ParentBook, PreviousBook, NextBook] {
        assert_eq!(
            id.spec().enabled(&state),
            Err(DisabledReason::FolderGrantDenied)
        );
    }
    assert_eq!(SetSinglePage.spec().checked(&state), Some(true));
    assert_eq!(SetFacingPages.spec().checked(&state), Some(false));
    assert_eq!(BookmarkToggle.spec().checked(&state), Some(false));

    let book = state.book.as_mut().unwrap();
    book.page_count = 3;
    book.can_turn_next = true;
    book.settings.page_mode = PageMode::WidePage;
    book.bookmarked = true;
    book.stretch = Stretch::ActualSize;
    assert_eq!(NextPage.spec().enabled(&state), Ok(()));
    assert_eq!(PageLeft.spec().enabled(&state), Ok(()));
    assert_eq!(
        PageRight.spec().enabled(&state),
        Err(DisabledReason::PageBoundary)
    );
    assert_eq!(ActualSize.spec().checked(&state), Some(true));
    assert_eq!(SetFacingPages.spec().checked(&state), Some(true));
    assert_eq!(BookmarkToggle.spec().checked(&state), Some(true));

    state.book.as_mut().unwrap().settings.read_order = ReadOrder::LeftToRight;
    assert_eq!(NextPage.spec().enabled(&state), Ok(()));
    assert_eq!(
        PageLeft.spec().enabled(&state),
        Err(DisabledReason::PageBoundary)
    );
    assert_eq!(PageRight.spec().enabled(&state), Ok(()));
    assert!(!TurnDirection::Previous.is_forward(ReadOrder::LeftToRight));
    let ltr = SetReadOrder
        .spec()
        .invocation(Some(Argument::ReadOrder(ReadOrder::LeftToRight)))
        .unwrap();
    assert_eq!(ltr.checked(&state), Some(true));
    assert_eq!(
        Fullscreen.spec().invocation(Some(Argument::PageNumber(1))),
        Err(ArgumentError::WrongKind {
            expected: ArgumentKind::Toggle,
            actual: ArgumentKind::PageNumber
        })
    );
    assert_eq!(
        PageRight
            .spec()
            .invocation(Some(Argument::Reversible(true))),
        Err(ArgumentError::Unexpected)
    );
    for (target, enabled) in [
        (0, Err(DisabledReason::PageOutOfRange)),
        (1, Ok(())),
        (3, Ok(())),
        (4, Err(DisabledReason::PageOutOfRange)),
    ] {
        let jump = JumpPage
            .spec()
            .invocation(Some(Argument::PageNumber(target)))
            .unwrap();
        assert_eq!(jump.enabled(&state), enabled);
    }

    state.window = Some(WindowState {
        background: Some(Background::Black),
        ..WindowState::default()
    });
    let enter = resolve_neeview("SetFullScreen")
        .unwrap()
        .invocation(None)
        .unwrap()
        .unwrap();
    let exit = resolve_neeview("CancelFullScreen")
        .unwrap()
        .invocation(None)
        .unwrap()
        .unwrap();
    assert_eq!(enter.enabled(&state), Ok(()));
    assert_eq!(
        exit.enabled(&state),
        Err(DisabledReason::AlreadyInFullscreenState)
    );
    assert_eq!(exit.checked(&state), Some(true));
    state.window.as_mut().unwrap().fullscreen = true;
    assert_eq!(
        enter.enabled(&state),
        Err(DisabledReason::AlreadyInFullscreenState)
    );
    assert_eq!(exit.enabled(&state), Ok(()));
    assert_eq!(Fullscreen.spec().checked(&state), Some(true));
    let black = resolve_neeview("SetBackgroundBlack")
        .unwrap()
        .invocation(None)
        .unwrap()
        .unwrap();
    assert_eq!(black.checked(&state), Some(true));

    for (id, policy, visible_chrome, hidden_chrome) in [
        (NextPage, OsdPolicy::Never, false, false),
        (TogglePageMode, OsdPolicy::WhenChromeHidden, false, true),
        (BookmarkToggle, OsdPolicy::Always, true, true),
    ] {
        assert_eq!(id.spec().osd, policy);
        assert_eq!(policy.should_show(false), visible_chrome);
        assert_eq!(policy.should_show(true), hidden_chrome);
    }
}

#[test]
fn open_reload_and_close_follow_the_window_the_address_and_the_book() {
    use CommandId::{CloseBook, OpenBook, ReloadBook};

    // NeeView's names resolve to the three book commands.
    for (name, id) in [
        ("LoadAs", OpenBook),
        ("ReLoad", ReloadBook),
        ("Unload", CloseBook),
    ] {
        let invocation = resolve_neeview(name).unwrap().invocation(None);
        assert_eq!(
            invocation.unwrap().map(|invocation| invocation.id()),
            Some(id),
            "{name}"
        );
    }

    // Opening needs a window and nothing else, even while another book loads.
    let mut state = ReaderState::default();
    assert_eq!(
        OpenBook.spec().enabled(&state),
        Err(DisabledReason::NoWindow)
    );
    state.window = Some(WindowState::default());
    state.loading = true;
    assert_eq!(OpenBook.spec().enabled(&state), Ok(()));

    // Closing stops a load or closes a book, and has nothing to do otherwise,
    // as `CanUnload` is true for a book or a busy loader.
    let mut state = ReaderState {
        window: Some(WindowState::default()),
        ..ReaderState::default()
    };
    assert_eq!(
        CloseBook.spec().enabled(&state),
        Err(DisabledReason::NoBook)
    );
    state.loading = true;
    assert_eq!(CloseBook.spec().enabled(&state), Ok(()));
    state.loading = false;
    state.retryable = true;
    assert_eq!(
        CloseBook.spec().enabled(&state),
        Err(DisabledReason::NoBook)
    );
    state.book = Some(BookState::default());
    assert_eq!(CloseBook.spec().enabled(&state), Ok(()));

    // Reloading needs an address: an open book, or one whose open failed. A
    // load in progress ignores it, as `RequestReLoad` does.
    let mut state = ReaderState::default();
    assert_eq!(
        ReloadBook.spec().enabled(&state),
        Err(DisabledReason::NoBook)
    );
    state.retryable = true;
    assert_eq!(ReloadBook.spec().enabled(&state), Ok(()));
    state.retryable = false;
    state.book = Some(BookState::default());
    assert_eq!(ReloadBook.spec().enabled(&state), Ok(()));
    state.loading = true;
    assert_eq!(
        ReloadBook.spec().enabled(&state),
        Err(DisabledReason::Loading)
    );
}

#[test]
fn bookmark_command_is_disabled_without_a_book() {
    use CommandId::BookmarkToggle;

    let spec = BookmarkToggle.spec();
    // No book, no window: nothing to bookmark, and nothing to check.
    let mut state = ReaderState::default();
    assert_eq!(spec.enabled(&state), Err(DisabledReason::NoBook));
    assert_eq!(spec.checked(&state), None);
    // A window alone is not a book.
    state.window = Some(WindowState::default());
    assert_eq!(spec.enabled(&state), Err(DisabledReason::NoBook));

    // A book the reader cannot keep a bookmark for, such as one opened
    // without a library, is refused with its own reason.
    state.book = Some(BookState::default());
    assert_eq!(spec.enabled(&state), Err(DisabledReason::CannotBookmark));
    assert_eq!(spec.checked(&state), Some(false));
    state.loading = true;
    assert_eq!(spec.enabled(&state), Err(DisabledReason::Loading));
    state.loading = false;

    // With a library the command is enabled whatever else the book has: the
    // page count does not matter and a first or last page is no boundary.
    state.book.as_mut().unwrap().can_bookmark = true;
    assert_eq!(spec.enabled(&state), Ok(()));
    assert_eq!(spec.checked(&state), Some(false));
    state.book.as_mut().unwrap().bookmarked = true;
    assert_eq!(spec.enabled(&state), Ok(()));
    assert_eq!(spec.checked(&state), Some(true));

    // Every mode of the shared Toggle parameter runs against the active book,
    // and the checked state follows the book and not the argument.
    for mode in [ToggleMode::Toggle, ToggleMode::On, ToggleMode::Off] {
        let invocation = spec.invocation(Some(Argument::Toggle(mode))).unwrap();
        assert_eq!(invocation.id(), BookmarkToggle);
        assert_eq!(invocation.argument(), Some(Argument::Toggle(mode)));
        assert_eq!(invocation.enabled(&state), Ok(()));
        assert_eq!(invocation.checked(&state), Some(true));
        assert_eq!(
            invocation.enabled(&ReaderState::default()),
            Err(DisabledReason::NoBook)
        );
    }
    assert_eq!(
        spec.invocation(None).unwrap().argument(),
        Some(Argument::Toggle(ToggleMode::Toggle))
    );
    assert!(spec.invocation(Some(Argument::PageNumber(1))).is_err());

    // The normal binding and the upstream name reach the same command, so a
    // shortcut and the palette both act on whichever book is open.
    let shortcuts = spec.preset_shortcuts(Preset::default());
    // macOS adds Command+D beside NeeView's Ctrl+D.
    assert_eq!(
        shortcuts[0].trigger,
        if cfg!(target_os = "macos") {
            "Meta+D"
        } else {
            "Ctrl+D"
        }
    );
    assert_eq!(
        shortcuts.len(),
        if cfg!(target_os = "macos") { 2 } else { 1 }
    );
    assert!(
        shortcuts
            .iter()
            .any(|shortcut| shortcut.trigger == "Ctrl+D")
    );
    assert_eq!(spec.aliases().collect::<Vec<_>>(), ["ToggleBookmark"]);
    let LegacyResolution::Command {
        base: LegacyName::Registered { id, .. },
        ..
    } = resolve_neeview("ToggleBookmark").unwrap()
    else {
        panic!("ToggleBookmark is a registered upstream name");
    };
    assert_eq!(id, BookmarkToggle);
    assert_eq!(
        CommandId::from_dotted("bookmark.toggle"),
        Some(BookmarkToggle)
    );
}

#[test]
fn filmstrip_commands_report_the_strip_and_need_it_for_auto_hide() {
    let state = |visible, hidden| ReaderState {
        window: Some(WindowState {
            filmstrip_visible: visible,
            filmstrip_hidden: hidden,
            ..WindowState::default()
        }),
        ..ReaderState::default()
    };
    let show = CommandId::ToggleFilmstrip.spec();
    let hide = CommandId::ToggleHideFilmstrip.spec();
    assert_eq!(show.availability, Availability::Window);
    assert_eq!(hide.availability, Availability::Filmstrip);
    // NeeView 46.3 hides the strip by default, and auto-hide waits for it.
    assert_eq!(show.enabled(&state(false, false)), Ok(()));
    assert_eq!(show.checked(&state(false, false)), Some(false));
    assert_eq!(
        hide.enabled(&state(false, false)),
        Err(DisabledReason::NoFilmstrip)
    );
    assert_eq!(show.checked(&state(true, false)), Some(true));
    assert_eq!(hide.enabled(&state(true, false)), Ok(()));
    assert_eq!(hide.checked(&state(true, false)), Some(false));
    assert_eq!(hide.checked(&state(true, true)), Some(true));
    assert_eq!(
        hide.enabled(&ReaderState::default()),
        Err(DisabledReason::NoWindow)
    );
}

#[test]
fn effect_commands_report_the_effects_and_need_a_known_profile() {
    let state = |enabled, panel, profiles: Vec<i32>| ReaderState {
        window: Some(WindowState {
            effects_enabled: enabled,
            effects_panel_visible: panel,
            ..WindowState::default()
        }),
        effect_profiles: profiles,
        ..ReaderState::default()
    };
    let toggle = CommandId::ToggleEffects.spec();
    let panel = CommandId::ToggleEffectsPanel.spec();
    let set = CommandId::SetEffectProfile.spec();
    assert_eq!(toggle.checked(&state(false, false, vec![0])), Some(false));
    assert_eq!(toggle.checked(&state(true, false, vec![0])), Some(true));
    assert_eq!(panel.checked(&state(false, true, vec![0])), Some(true));
    for spec in [toggle, panel, CommandId::NextEffectProfile.spec()] {
        assert_eq!(spec.enabled(&state(false, false, vec![0])), Ok(()));
        assert_eq!(
            spec.enabled(&ReaderState::default()),
            Err(DisabledReason::NoWindow)
        );
    }
    // NeeView's `SetEffectProfile` runs only for an id some profile has.
    let to = |id| {
        set.invocation(Some(Argument::EffectProfile(id)))
            .expect("the command takes a profile id")
    };
    let profiles = state(false, false, vec![0, 3]);
    assert_eq!(
        set.enabled(&profiles),
        Ok(()),
        "the default asks for profile 0"
    );
    assert_eq!(to(3).enabled(&profiles), Ok(()));
    assert_eq!(
        to(4).enabled(&profiles),
        Err(DisabledReason::NoEffectProfile)
    );
    assert_eq!(
        set.enabled(&ReaderState::default()),
        Err(DisabledReason::NoWindow)
    );
    assert_eq!(set.osd, OsdPolicy::Always);
    assert_eq!(panel.osd, OsdPolicy::Never);
}

#[test]
fn the_slider_auto_hide_toggle_needs_the_slider_and_reports_its_setting() {
    let state = |visible, hidden| ReaderState {
        window: Some(WindowState {
            slider_visible: visible,
            slider_hidden: hidden,
            ..WindowState::default()
        }),
        ..ReaderState::default()
    };
    let hide = CommandId::ToggleHidePageSlider.spec();
    assert_eq!(hide.id.as_str(), "panel.page-slider.hide-toggle");
    assert_eq!(hide.availability, Availability::Slider);
    assert_eq!(hide.parameters, ParameterSchema::None);
    // NeeView's `CanExecute` is `Slider.IsEnabled`.
    assert_eq!(
        hide.enabled(&state(false, false)),
        Err(DisabledReason::NoSlider)
    );
    assert_eq!(hide.enabled(&state(true, false)), Ok(()));
    assert_eq!(hide.checked(&state(true, false)), Some(false));
    assert_eq!(hide.checked(&state(true, true)), Some(true));
    assert_eq!(
        hide.enabled(&ReaderState::default()),
        Err(DisabledReason::NoWindow)
    );
    assert!(matches!(
        resolve_neeview("ToggleHidePageSlider").unwrap(),
        LegacyResolution::Command {
            base: LegacyName::Registered {
                id: CommandId::ToggleHidePageSlider,
                ..
            },
            ..
        }
    ));
}

#[test]
fn view_and_transform_keys_bind_the_same_commands_in_all_six_presets() {
    for preset in Preset::NEEVIEW {
        let mut holders: BTreeMap<String, CommandId> = BTreeMap::new();
        for spec in CommandId::all() {
            for shortcut in spec.preset_shortcuts(preset) {
                if let Some(other) = holders.insert(shortcut.trigger.clone(), spec.id) {
                    panic!(
                        "{preset:?}: {} is bound to {other} and {}",
                        shortcut.trigger, spec.id
                    );
                }
            }
        }
        for (trigger, id) in [
            ("[", CommandId::RotateLeft),
            ("]", CommandId::RotateRight),
            ("V", CommandId::FlipVertical),
            ("=", CommandId::ZoomIn),
            ("Plus", CommandId::ZoomIn),
            ("Shift+=", CommandId::ZoomIn),
            ("Minus", CommandId::ZoomOut),
            ("_", CommandId::ZoomOut),
            ("Shift+Minus", CommandId::ZoomOut),
            ("Shift+R", CommandId::ResetView),
        ] {
            assert_eq!(holders[trigger], id, "{preset:?}: {trigger}");
        }
        // The two views keep their own keys beside them.
        assert_eq!(holders["R"], CommandId::RefitView, "{preset:?}");
        assert_eq!(holders["H"], CommandId::ToggleHistory, "{preset:?}");
    }
    // Zoom answers to a held key, which the rotate, flip and reset keys do not.
    for id in [CommandId::ZoomIn, CommandId::ZoomOut] {
        assert!(id.repeats_when_held(), "{id}");
    }
    for id in [
        CommandId::ResetView,
        CommandId::RotateLeft,
        CommandId::RotateRight,
        CommandId::FlipHorizontal,
        CommandId::FlipVertical,
    ] {
        assert!(!id.repeats_when_held(), "{id}");
    }
}

#[test]
fn loupe_commands_resolve_and_check_active_state() {
    use CommandId::{LoupeOff, LoupeOn, LoupeScaleDown, LoupeScaleUp, ToggleLoupe};

    for (name, id) in [
        ("ToggleIsLoupe", ToggleLoupe),
        ("LoupeOn", LoupeOn),
        ("LoupeOff", LoupeOff),
        ("LoupeScaleUp", LoupeScaleUp),
        ("LoupeScaleDown", LoupeScaleDown),
    ] {
        let invocation = resolve_neeview(name)
            .unwrap()
            .invocation(None)
            .unwrap()
            .unwrap();
        assert_eq!(invocation.id(), id, "{name}");
    }

    assert!(LoupeScaleUp.repeats_when_held());
    assert!(LoupeScaleDown.repeats_when_held());
    assert!(!ToggleLoupe.repeats_when_held());
    assert!(!LoupeOn.repeats_when_held());
    assert!(!LoupeOff.repeats_when_held());

    let mut state = ReaderState {
        book: Some(BookState {
            page_count: 3,
            loupe_active: false,
            ..BookState::default()
        }),
        window: Some(WindowState::default()),
        ..ReaderState::default()
    };
    assert_eq!(ToggleLoupe.spec().enabled(&state), Ok(()));
    assert_eq!(ToggleLoupe.spec().checked(&state), Some(false));
    assert_eq!(LoupeOn.spec().enabled(&state), Ok(()));
    assert_eq!(LoupeOff.spec().enabled(&state), Ok(()));
    assert_eq!(
        LoupeScaleUp.spec().enabled(&state),
        Err(DisabledReason::LoupeInactive)
    );
    assert_eq!(
        LoupeScaleDown.spec().enabled(&state),
        Err(DisabledReason::LoupeInactive)
    );

    state.book.as_mut().unwrap().loupe_active = true;
    assert_eq!(ToggleLoupe.spec().checked(&state), Some(true));
    assert_eq!(LoupeOn.spec().checked(&state), Some(true));
    assert_eq!(LoupeScaleUp.spec().enabled(&state), Ok(()));
    assert_eq!(LoupeScaleDown.spec().enabled(&state), Ok(()));
}

#[test]
fn gestures_and_tap_zones_follow_neeviews_presets() {
    let gestures = |preset: Preset| -> BTreeMap<String, (CommandId, u8)> {
        let mut gestures = BTreeMap::new();
        for spec in CommandId::all() {
            for gesture in spec.preset_gestures(preset) {
                assert!(!gesture.native);
                assert!(
                    gestures
                        .insert(gesture.trigger.clone(), (spec.id, gesture.variant))
                        .is_none(),
                    "{preset:?}: {} is bound twice",
                    gesture.trigger
                );
            }
        }
        gestures
    };
    let base = Preset::default();
    let swapped = Preset {
        order: PageReadOrder::LeftToRight,
        ..base
    };
    let right_to_left = gestures(base);
    assert_eq!(right_to_left["UD"], (CommandId::ReloadBook, 0));
    assert_eq!(right_to_left["L"], (CommandId::NextPage, 0));
    assert_eq!(right_to_left["R"], (CommandId::PreviousPage, 0));
    assert_eq!(right_to_left["UR"], (CommandId::FirstPage, 0));
    assert_eq!(right_to_left["U"], (CommandId::Fullscreen, 0));
    assert_eq!(
        right_to_left.len(),
        12,
        "every NeeView gesture of the roster"
    );
    // The input scheme leaves gestures alone, and a left-to-right preset
    // swaps those of the page pairs only.
    for scheme in [InputScheme::TypeB, InputScheme::TypeC] {
        assert_eq!(gestures(Preset { scheme, ..base }), right_to_left);
    }
    let left_to_right = gestures(swapped);
    assert_eq!(left_to_right["L"], (CommandId::PreviousPage, 0));
    assert_eq!(left_to_right["R"], (CommandId::NextPage, 0));
    assert_eq!(left_to_right["UR"], (CommandId::LastPage, 0));
    assert_eq!(left_to_right["UD"], (CommandId::ReloadBook, 0));
    assert_eq!(left_to_right["RU"], (CommandId::SetSinglePage, 0));

    // Touch stays with its command in every preset.
    let mut zones = BTreeMap::new();
    for spec in CommandId::all() {
        for zone in spec.preset_touches() {
            assert!(!zone.native);
            assert!(zones.insert(zone.trigger.clone(), spec.id).is_none());
        }
    }
    assert_eq!(
        zones.into_iter().collect::<Vec<_>>(),
        [
            ("TouchL1".to_owned(), CommandId::NextPage),
            ("TouchL2".to_owned(), CommandId::NextPage),
            ("TouchR1".to_owned(), CommandId::PreviousPage),
            ("TouchR2".to_owned(), CommandId::PreviousPage),
        ]
    );

    // Native shortcuts say so, and come before the upstream ones.
    let first = CommandId::FirstPage.spec().preset_shortcuts(base);
    assert_eq!(
        first
            .iter()
            .map(|shortcut| (shortcut.trigger.as_str(), shortcut.native))
            .collect::<Vec<_>>(),
        [("Home", true), ("Ctrl+Right", false)]
    );
    let palette = CommandId::CommandPalette.spec().preset_shortcuts(base);
    assert!(palette.iter().all(|shortcut| shortcut.native));
}

#[test]
fn every_neeview_canvas_command_resolves_and_the_inspector_reports_its_state() {
    use CommandId::*;
    for (name, color) in [
        ("SetBackgroundCheck", Background::Check),
        ("SetBackgroundCheckDark", Background::CheckDark),
        ("SetBackgroundCustom", Background::Custom),
    ] {
        let invocation = resolve_neeview(name)
            .unwrap()
            .invocation(None)
            .unwrap()
            .unwrap();
        assert_eq!(invocation.id(), SetBackground);
        assert_eq!(invocation.argument(), Some(Argument::Background(color)));
        let state = ReaderState {
            window: Some(WindowState {
                background: Some(color),
                ..WindowState::default()
            }),
            ..ReaderState::default()
        };
        assert_eq!(invocation.checked(&state), Some(true));
        assert_eq!(invocation.enabled(&state), Ok(()));
    }
    let toggle = resolve_neeview("ToggleBackground")
        .unwrap()
        .invocation(None)
        .unwrap()
        .unwrap();
    assert_eq!(toggle.id(), ToggleBackground);
    assert_eq!(toggle.argument(), None);
    assert_eq!(ToggleBackground.spec().osd, OsdPolicy::WhenChromeHidden);
    assert_eq!(ToggleBackground.as_str(), "view.background.toggle");

    // The inspector is Leafturn's: no NeeView name and no default key.
    let inspector = TokenInspector.spec();
    assert_eq!(inspector.id.as_str(), "app.token-inspector");
    assert!(inspector.legacy.is_empty());
    assert!(inspector.preset_shortcuts(Preset::default()).is_empty());
    let mut state = ReaderState {
        window: Some(WindowState::default()),
        ..ReaderState::default()
    };
    assert_eq!(inspector.checked(&state), Some(false));
    state.window.as_mut().unwrap().token_inspector = true;
    assert_eq!(inspector.checked(&state), Some(true));
    assert_eq!(
        inspector.enabled(&ReaderState::default()),
        Err(DisabledReason::NoWindow)
    );
}

#[test]
fn wide_and_divide_page_commands_require_their_page_mode() {
    let book_state = |page_mode, wide_page, divide_page| ReaderState {
        book: Some(BookState {
            settings: lt_core::book_setting::BookSetting {
                page_mode,
                wide_page,
                divide_page,
                ..lt_core::book_setting::BookSetting::default()
            },
            ..BookState::default()
        }),
        ..ReaderState::default()
    };
    let divide = CommandId::ToggleDividePages.spec();
    let wide = CommandId::ToggleWidePages.spec();
    assert_eq!(
        divide.availability,
        Availability::PageMode(PageMode::SinglePage)
    );
    assert_eq!(
        wide.availability,
        Availability::PageMode(PageMode::WidePage)
    );

    let single = book_state(PageMode::SinglePage, true, false);
    assert_eq!(divide.enabled(&single), Ok(()));
    assert_eq!(divide.checked(&single), Some(false));
    assert_eq!(
        wide.enabled(&single),
        Err(DisabledReason::RequiresFacingPages)
    );
    assert_eq!(wide.checked(&single), Some(true));

    let facing = book_state(PageMode::WidePage, false, true);
    assert_eq!(wide.enabled(&facing), Ok(()));
    assert_eq!(wide.checked(&facing), Some(false));
    assert_eq!(
        divide.enabled(&facing),
        Err(DisabledReason::RequiresSinglePage)
    );
    assert_eq!(divide.checked(&facing), Some(true));

    let loading = ReaderState {
        loading: true,
        ..single
    };
    assert_eq!(divide.enabled(&loading), Err(DisabledReason::Loading));
    assert_eq!(wide.enabled(&loading), Err(DisabledReason::Loading));
    assert_eq!(
        divide.enabled(&ReaderState::default()),
        Err(DisabledReason::NoBook)
    );
    assert_eq!(
        wide.enabled(&ReaderState::default()),
        Err(DisabledReason::NoBook)
    );
}

#[test]
fn strip_spread_shift_and_slideshow_commands_resolve_and_report_state() {
    use CommandId::{
        PauseSlideshow, PlaySlideshow, SetStripOrientation, ToggleSlideshow, ToggleSpreadShift,
        ToggleStripMode, ToggleStripOrientation,
    };

    for (legacy, expected_id) in [
        ("ToggleIsPanorama", ToggleStripMode),
        ("TogglePageOrientation", ToggleStripOrientation),
        ("SetPageOrientationHorizontal", SetStripOrientation),
        ("SetPageOrientationVertical", SetStripOrientation),
        ("ToggleIsSupportedSingleFirstPage", ToggleSpreadShift),
        ("ToggleSlideShow", ToggleSlideshow),
    ] {
        let invocation = resolve_neeview(legacy)
            .unwrap()
            .invocation(None)
            .unwrap()
            .unwrap();
        assert_eq!(invocation.id(), expected_id, "{legacy}");
    }

    // ToggleSlideShow drops F5 from Leafturn presets so book.reload keeps F5.
    for preset in Preset::ALL {
        assert!(ToggleSlideshow.spec().preset_shortcuts(preset).is_empty());
    }

    // Availability & checked states on empty vs open book.
    let mut state = ReaderState::default();
    assert_eq!(
        ToggleSlideshow.spec().enabled(&state),
        Err(DisabledReason::NoBook)
    );
    state.book = Some(BookState::default());
    assert_eq!(
        ToggleSlideshow.spec().enabled(&state),
        Err(DisabledReason::NoPages)
    );
    assert_eq!(
        PlaySlideshow.spec().enabled(&state),
        Err(DisabledReason::NoPages)
    );
    assert_eq!(
        PauseSlideshow.spec().enabled(&state),
        Err(DisabledReason::NoPages)
    );
    assert_eq!(ToggleStripMode.spec().enabled(&state), Ok(()));
    assert_eq!(ToggleSpreadShift.spec().enabled(&state), Ok(()));

    let book = state.book.as_mut().unwrap();
    book.page_count = 4;
    book.strip_mode = true;
    book.strip_orientation = lt_command::StripOrientation::Vertical;
    book.settings.single_first_page = true;
    assert_eq!(
        PauseSlideshow.spec().enabled(&state),
        Err(DisabledReason::SlideshowInactive)
    );
    assert_eq!(
        CommandId::LoupeOn.spec().enabled(&state),
        Err(DisabledReason::LoupeInStrip)
    );
    state.book.as_mut().unwrap().slideshow_playing = true;
    assert_eq!(ToggleStripMode.spec().checked(&state), Some(true));
    assert_eq!(ToggleSpreadShift.spec().checked(&state), Some(true));
    assert_eq!(ToggleSlideshow.spec().checked(&state), Some(true));
    assert_eq!(PlaySlideshow.spec().checked(&state), Some(true));
    assert_eq!(ToggleSlideshow.spec().enabled(&state), Ok(()));
    assert_eq!(PlaySlideshow.spec().enabled(&state), Ok(()));
    assert_eq!(PauseSlideshow.spec().enabled(&state), Ok(()));
    state.loading = true;
    assert_eq!(PauseSlideshow.spec().enabled(&state), Ok(()));
    assert_eq!(ToggleSlideshow.spec().enabled(&state), Ok(()));
    state.loading = false;

    let vert = SetStripOrientation
        .spec()
        .invocation(Some(Argument::StripOrientation(
            lt_command::StripOrientation::Vertical,
        )))
        .unwrap();
    let horiz = SetStripOrientation
        .spec()
        .invocation(Some(Argument::StripOrientation(
            lt_command::StripOrientation::Horizontal,
        )))
        .unwrap();
    assert_eq!(vert.checked(&state), Some(true));
    assert_eq!(horiz.checked(&state), Some(false));
}

#[test]
fn the_schemes_name_themselves_once_and_split_neeviews_from_leafturns() {
    assert_eq!(InputScheme::ALL.len(), 6);
    let names: BTreeSet<_> = InputScheme::ALL.map(InputScheme::name).into();
    assert_eq!(names.len(), 6);
    let labels: BTreeSet<_> = InputScheme::ALL.map(InputScheme::label).into();
    assert_eq!(labels.len(), 6);
    for scheme in InputScheme::ALL {
        assert_eq!(InputScheme::from_name(scheme.name()), Some(scheme));
    }
    assert_eq!(InputScheme::from_name("TypeD"), None);
    assert_eq!(InputScheme::from_name("vim"), None);
    let neeview: Vec<_> = InputScheme::ALL
        .into_iter()
        .filter(|scheme| scheme.is_neeview())
        .collect();
    assert_eq!(
        neeview,
        [InputScheme::TypeA, InputScheme::TypeB, InputScheme::TypeC]
    );
    assert_eq!(InputScheme::Mpv.label(), "mpv");
    assert_eq!(Preset::ALL.len(), 12);
    assert_eq!(
        Preset::ALL
            .iter()
            .copied()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        12
    );
    assert_eq!(&Preset::ALL[..6], &Preset::NEEVIEW[..]);
}

/// The triggers each scheme gives a command, as written in the roster.
fn triggers(preset: Preset, id: CommandId) -> Vec<String> {
    id.spec()
        .preset_shortcuts(preset)
        .into_iter()
        .map(|shortcut| shortcut.trigger)
        .collect()
}

fn has(preset: Preset, id: CommandId, trigger: &str) -> bool {
    triggers(preset, id).iter().any(|have| have == trigger)
}

#[test]
fn leafturns_schemes_leave_neeviews_presets_and_gestures_alone() {
    for order in [PageReadOrder::RightToLeft, PageReadOrder::LeftToRight] {
        let type_a = Preset {
            scheme: InputScheme::TypeA,
            order,
        };
        for scheme in [InputScheme::Modern, InputScheme::Vim, InputScheme::Mpv] {
            let own = Preset { scheme, order };
            for spec in CommandId::all() {
                assert_eq!(
                    spec.preset_gestures(own),
                    spec.preset_gestures(type_a),
                    "{own:?}"
                );
            }
        }
    }
    // The three NeeView schemes take none of Leafturn's keys.
    for preset in Preset::NEEVIEW {
        for spec in CommandId::all() {
            for shortcut in spec.preset_shortcuts(preset) {
                assert!(
                    ![
                        "Space",
                        "Shift+Space",
                        "Backspace",
                        "Ctrl+WheelUp",
                        "Shift+G"
                    ]
                    .contains(&shortcut.trigger.as_str()),
                    "{preset:?} {}",
                    spec.id
                );
            }
        }
    }
}

#[test]
fn leafturns_schemes_bind_their_own_keys_and_free_the_ones_they_take() {
    use CommandId::*;
    use InputScheme::{Modern, Mpv, Vim};
    let rtl = |scheme| Preset {
        scheme,
        order: PageReadOrder::RightToLeft,
    };
    for (scheme, id, trigger) in [
        (Modern, NextPage, "Space"),
        (Modern, ZoomIn, "Ctrl+WheelUp"),
        (Modern, ZoomOut, "Ctrl+WheelDown"),
        (Modern, ToggleHistory, "H"),
        (Vim, PageLeft, "H"),
        (Vim, PageRight, "L"),
        (Vim, FirstPage, "G"),
        (Vim, LastPage, "Shift+G"),
        (Vim, ToggleHistory, "Ctrl+H"),
        (Mpv, NextOnePage, "."),
        (Mpv, PreviousOnePage, "OemComma"),
        (Mpv, ResetView, "Backspace"),
        (Mpv, Fullscreen, "F"),
        (Mpv, FitToWindow, "Shift+F"),
        (Mpv, RotateRight, "R"),
        (Mpv, RotateLeft, "Shift+R"),
        (Mpv, RefitView, "Ctrl+R"),
    ] {
        assert!(has(rtl(scheme), id, trigger), "{scheme:?} {id} {trigger}");
    }
    assert!(!has(rtl(Vim), ToggleHistory, "H"));
    assert!(!has(rtl(Mpv), FitToWindow, "F"));
    assert!(!has(rtl(Mpv), RefitView, "R"));
    assert!(!has(rtl(Mpv), ResetView, "Shift+R"));
}

#[test]
fn leafturns_directional_keys_swap_with_the_reading_order() {
    use CommandId::*;
    for scheme in [InputScheme::Modern, InputScheme::Vim, InputScheme::Mpv] {
        let rtl = Preset {
            scheme,
            order: PageReadOrder::RightToLeft,
        };
        let ltr = Preset {
            scheme,
            order: PageReadOrder::LeftToRight,
        };
        let (left, right) = if scheme == InputScheme::Vim {
            ("Shift+H", "Shift+L")
        } else {
            ("Shift+Left", "Shift+Right")
        };
        assert!(has(rtl, NextOnePage, left), "{scheme:?}");
        assert!(has(rtl, PreviousOnePage, right), "{scheme:?}");
        assert!(has(ltr, PreviousOnePage, left), "{scheme:?}");
        assert!(has(ltr, NextOnePage, right), "{scheme:?}");
        assert!(!has(ltr, NextOnePage, left), "{scheme:?}");
        // A side's key runs the command with the default, reversible, argument.
        let side = NextOnePage
            .spec()
            .preset_shortcuts(rtl)
            .into_iter()
            .find(|shortcut| shortcut.trigger == left)
            .unwrap();
        assert_eq!(side.argument, None);
        // A key that names a step or a place never reverses, and stays put.
        for (id, trigger) in [(NextPage, "Space"), (PreviousPage, "Shift+Space")] {
            assert!(has(rtl, id, trigger) && has(ltr, id, trigger), "{scheme:?}");
            let shortcut = id
                .spec()
                .preset_shortcuts(rtl)
                .into_iter()
                .find(|shortcut| shortcut.trigger == trigger)
                .unwrap();
            assert_eq!(shortcut.argument, Some(Argument::Reversible(false)));
        }
    }
}

#[test]
fn playlist_commands_need_a_library_and_marks_and_check_the_current_page() {
    use CommandId::{NextPlaylistMark, PlaylistPageToggle, PreviousPlaylistMark};

    let mut state = ReaderState {
        book: Some(BookState {
            page_count: 3,
            ..BookState::default()
        }),
        window: Some(WindowState::default()),
        ..ReaderState::default()
    };
    assert_eq!(
        PlaylistPageToggle.spec().enabled(&state),
        Err(DisabledReason::NoLibrary)
    );
    for id in [PreviousPlaylistMark, NextPlaylistMark] {
        assert_eq!(
            id.spec().enabled(&state),
            Err(DisabledReason::NoPlaylistMarks)
        );
    }
    assert_eq!(PlaylistPageToggle.spec().checked(&state), Some(false));

    let book = state.book.as_mut().unwrap();
    book.can_playlist = true;
    book.has_playlist_marks = true;
    book.playlist_page = true;
    for id in [PlaylistPageToggle, PreviousPlaylistMark, NextPlaylistMark] {
        assert_eq!(id.spec().enabled(&state), Ok(()), "{id}");
    }
    assert_eq!(PlaylistPageToggle.spec().checked(&state), Some(true));
    assert_eq!(PreviousPlaylistMark.spec().checked(&state), None);

    state.book.as_mut().unwrap().page_count = 0;
    assert_eq!(
        PlaylistPageToggle.spec().enabled(&state),
        Err(DisabledReason::NoPages)
    );
    state.loading = true;
    assert_eq!(
        NextPlaylistMark.spec().enabled(&state),
        Err(DisabledReason::Loading)
    );

    // NeeView's name for the toggle, and the retired page-mark names of
    // NeeView 37 for the moves, reach the commands.
    for (old, id) in [
        ("PrevPagemarkInBook", PreviousPlaylistMark),
        ("NextPagemarkInBook", NextPlaylistMark),
        ("TogglePlaylistItem", PlaylistPageToggle),
    ] {
        let invocation = resolve_neeview(old)
            .unwrap()
            .invocation(None)
            .unwrap()
            .unwrap();
        assert_eq!(invocation.id(), id, "{old}");
    }
    assert_eq!(
        PlaylistPageToggle
            .spec()
            .invocation(None)
            .unwrap()
            .argument(),
        Some(Argument::Toggle(ToggleMode::Toggle))
    );
}
