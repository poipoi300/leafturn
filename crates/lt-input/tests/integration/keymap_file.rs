//! `keymap.toml` holds the user's changes and nothing else, under every
//! preset NeeView offers.

use lt_command::{CommandId, InputScheme, PageReadOrder, Preset};
use lt_input::{
    Keymap, Overrides, Resolution, ShortcutEditor, Slot, Trigger,
    editor::first_slot,
    keymap_file::{decode, encode},
};

fn trigger(text: &str) -> Trigger {
    text.parse().unwrap()
}

fn runs(keymap: &Keymap, text: &str) -> Option<Slot> {
    keymap.lookup(&trigger(text)).map(|binding| binding.slot)
}

/// The command keys of the `Shortcuts` table, as written.
fn written(text: &str) -> Vec<String> {
    let document: toml::Table = toml::from_str(text).unwrap();
    document
        .get("Shortcuts")
        .and_then(toml::Value::as_table)
        .map(|table| table.keys().cloned().collect())
        .unwrap_or_default()
}

#[test]
fn keymap_overrides_round_trip_sparsely_over_presets() {
    let rotate = first_slot(CommandId::RotateRight);
    let next = first_slot(CommandId::NextPage);
    let first = first_slot(CommandId::FirstPage);
    let refit = first_slot(CommandId::RefitView);
    let pan_up = Slot {
        command: CommandId::PanView,
        variant: 0,
    };
    for scheme in InputScheme::ALL
        .into_iter()
        .filter(|scheme| scheme.is_neeview())
    {
        for order in [PageReadOrder::RightToLeft, PageReadOrder::LeftToRight] {
            let preset = Preset { scheme, order };
            let label = format!("{preset:?}");
            let mut editor = ShortcutEditor::new(&Overrides::new(preset)).unwrap();
            let untouched = encode(editor.overrides()).unwrap();
            assert!(written(&untouched).is_empty(), "{label}: {untouched}");

            // A new key, a removed preset key, a key taken from another
            // command, and a pan direction of its own.
            editor
                .bind(rotate, trigger("Shift+Q"), Resolution::Refuse)
                .unwrap();
            assert!(editor.unbind(next, trigger("PageDown")).unwrap(), "{label}");
            editor
                .bind(rotate, trigger("R"), Resolution::Reassign)
                .unwrap();
            editor
                .bind(pan_up, trigger("W"), Resolution::Refuse)
                .unwrap();
            // A key bound and removed again, and a preset key removed and
            // restored, leave nothing behind.
            editor
                .bind(first, trigger("Ctrl+Shift+F12"), Resolution::Refuse)
                .unwrap();
            editor.unbind(first, trigger("Ctrl+Shift+F12")).unwrap();
            editor.unbind(first, trigger("Home")).unwrap();
            editor
                .bind(first, trigger("Home"), Resolution::Refuse)
                .unwrap();

            let text = encode(editor.overrides()).unwrap();
            let mut keys = written(&text);
            keys.sort();
            assert_eq!(
                keys,
                ["page.next", "view.pan", "view.refit", "view.rotate.right"],
                "{label}: {text}"
            );
            assert!(text.contains("[Shortcuts.\"view.pan\"]"), "{label}: {text}");
            assert!(text.contains("\"view.refit\" = []"), "{label}: {text}");

            let loaded = decode(&text).unwrap();
            assert_eq!(&loaded, editor.overrides(), "{label}");
            assert_eq!(loaded.base, preset, "{label}");
            let reloaded = ShortcutEditor::new(&loaded).unwrap();
            let keymap = reloaded.keymap();
            assert_eq!(runs(keymap, "Shift+Q"), Some(rotate), "{label}");
            assert_eq!(runs(keymap, "R"), Some(rotate), "{label}");
            assert_eq!(runs(keymap, "PageDown"), None, "{label}");
            assert_eq!(runs(keymap, "W"), Some(pan_up), "{label}");
            assert!(reloaded.shortcut(refit).triggers.is_empty(), "{label}");
            assert!(reloaded.shortcut(refit).modified, "{label}");
            assert_eq!(runs(keymap, "Home"), Some(first), "{label}");
            assert!(keymap.conflicts().is_empty(), "{label}");
            // The restored Home keeps the preset's parameter: it never
            // reverses.
            assert_eq!(
                keymap.lookup(&trigger("Home")).unwrap().invocation,
                Keymap::preset(preset)
                    .unwrap()
                    .lookup(&trigger("Home"))
                    .unwrap()
                    .invocation,
                "{label}"
            );

            // Resetting a command removes it from the file, and resetting
            // everything leaves the preset alone.
            assert!(editor.reset(next).unwrap());
            let text = encode(editor.overrides()).unwrap();
            assert!(!written(&text).contains(&"page.next".to_owned()), "{text}");
            assert_eq!(&decode(&text).unwrap(), editor.overrides());
            assert!(editor.reset_all().unwrap());
            let text = encode(editor.overrides()).unwrap();
            assert!(written(&text).is_empty(), "{label}: {text}");
            assert_eq!(decode(&text).unwrap(), Overrides::new(preset));
            assert_eq!(text, untouched, "{label}");

            // Drag actions, gestures, tap zones and the tap-zone grid also
            // round-trip sparsely across every preset.
            editor
                .bind_drag(
                    lt_input::DragActionId::MarqueeZoom,
                    "MiddleButton".parse().unwrap(),
                    Resolution::Refuse,
                )
                .unwrap();
            editor
                .bind_gesture(rotate, "DU".parse().unwrap(), Resolution::Refuse)
                .unwrap();
            editor
                .bind_tap(first, lt_input::TapZone::Center, Resolution::Refuse)
                .unwrap();
            let grid = lt_input::TapZoneGrid::new(0.35, 0.5, None, true).unwrap();
            editor.set_tap_grid(grid).unwrap();

            let full = encode(editor.overrides()).unwrap();
            assert!(full.contains("[DragActions]"), "{label}: {full}");
            assert!(full.contains("[Gestures]"), "{label}: {full}");
            assert!(full.contains("[TapZones]"), "{label}: {full}");
            assert!(full.contains("[TapGrid]"), "{label}: {full}");
            let full_loaded = decode(&full).unwrap();
            assert_eq!(&full_loaded, editor.overrides(), "{label}");
            assert!(editor.reset_all().unwrap());
            assert_eq!(encode(editor.overrides()).unwrap(), untouched, "{label}");
        }
    }
}

#[test]
fn leafturns_schemes_round_trip_by_name_and_switch_without_losing_changes() {
    let rotate = first_slot(CommandId::RotateRight);
    let zoom = first_slot(CommandId::ZoomIn);
    for scheme in InputScheme::ALL {
        for order in [PageReadOrder::RightToLeft, PageReadOrder::LeftToRight] {
            let preset = Preset { scheme, order };
            let label = format!("{preset:?}");
            let text = encode(&Overrides::new(preset)).unwrap();
            assert!(
                text.contains(&format!("PresetInputScheme = \"{}\"", scheme.name())),
                "{label}: {text}"
            );
            assert!(written(&text).is_empty(), "{label}: {text}");
            assert_eq!(decode(&text).unwrap(), Overrides::new(preset), "{label}");
            assert!(
                Keymap::preset(preset).unwrap().conflicts().is_empty(),
                "{label}"
            );
        }
    }

    // One change, carried through every preset and through the file.
    let mut editor = ShortcutEditor::new(&Overrides::default()).unwrap();
    editor
        .bind(rotate, trigger("Shift+Q"), Resolution::Refuse)
        .unwrap();
    editor
        .bind(zoom, trigger("Ctrl+Shift+Z"), Resolution::Refuse)
        .unwrap();
    for to in Preset::ALL {
        editor.set_preset(to).unwrap();
        let text = encode(editor.overrides()).unwrap();
        assert!(
            text.contains(&format!("PresetInputScheme = \"{}\"", to.scheme.name())),
            "{to:?}: {text}"
        );
        let loaded = decode(&text).unwrap();
        assert_eq!(&loaded, editor.overrides(), "{to:?}");
        let reloaded = ShortcutEditor::new(&loaded).unwrap();
        assert_eq!(runs(reloaded.keymap(), "Shift+Q"), Some(rotate), "{to:?}");
        assert_eq!(
            runs(reloaded.keymap(), "Ctrl+Shift+Z"),
            Some(zoom),
            "{to:?}"
        );
        assert!(reloaded.keymap().conflicts().is_empty(), "{to:?}");
    }

    // The same file under each spelling decodes to its scheme.
    for scheme in InputScheme::ALL {
        let text = format!(
            "schema_version = 1\n[Command]\nPresetInputScheme = \"{}\"\nPresetPageReadOrder = \"LeftToRight\"\n",
            scheme.name()
        );
        let loaded = decode(&text).unwrap();
        assert_eq!(loaded.base.scheme, scheme);
        assert_eq!(loaded.base.order, PageReadOrder::LeftToRight);
    }
    for spelling in ["TypeD", "vim", "mpv", "Type A", ""] {
        let text = format!("schema_version = 1\n[Command]\nPresetInputScheme = \"{spelling}\"\n");
        assert!(decode(&text).is_err(), "{spelling:?}");
    }
}

#[test]
fn leafturns_keys_run_their_commands_in_both_reading_orders() {
    use CommandId::{
        FirstPage, Fullscreen, NextOnePage, NextPage, PageLeft, PageRight, PanView,
        PreviousOnePage, ResetView, ZoomIn,
    };
    let pan = |variant| Slot {
        command: PanView,
        variant,
    };
    for order in [PageReadOrder::RightToLeft, PageReadOrder::LeftToRight] {
        let keymap = |scheme| Keymap::preset(Preset { scheme, order }).unwrap();
        let vim = keymap(InputScheme::Vim);
        assert_eq!(runs(&vim, "H"), Some(first_slot(PageLeft)));
        assert_eq!(runs(&vim, "L"), Some(first_slot(PageRight)));
        assert_eq!(runs(&vim, "J"), Some(pan(1)));
        assert_eq!(runs(&vim, "K"), Some(pan(0)));
        assert_eq!(runs(&vim, "G"), Some(first_slot(FirstPage)));
        let (left, right) = match order {
            PageReadOrder::RightToLeft => (NextOnePage, PreviousOnePage),
            PageReadOrder::LeftToRight => (PreviousOnePage, NextOnePage),
        };
        assert_eq!(runs(&vim, "Shift+H"), Some(first_slot(left)));
        assert_eq!(runs(&vim, "Shift+L"), Some(first_slot(right)));
        let modern = keymap(InputScheme::Modern);
        assert_eq!(runs(&modern, "Space"), Some(first_slot(NextPage)));
        assert_eq!(runs(&modern, "Ctrl+WheelUp"), Some(first_slot(ZoomIn)));
        assert_eq!(runs(&modern, "Shift+Left"), Some(first_slot(left)));
        let mpv = keymap(InputScheme::Mpv);
        assert_eq!(runs(&mpv, "Backspace"), Some(first_slot(ResetView)));
        assert_eq!(runs(&mpv, "F"), Some(first_slot(Fullscreen)));
        assert_eq!(runs(&mpv, "."), Some(first_slot(NextOnePage)));
        assert_eq!(runs(&mpv, "OemComma"), Some(first_slot(PreviousOnePage)));
        // Space never reverses, so the book's direction cannot turn it back.
        let space = modern.lookup(&trigger("Space")).unwrap().invocation;
        assert_eq!(
            space.argument(),
            Some(lt_command::Argument::Reversible(false))
        );
    }
}
