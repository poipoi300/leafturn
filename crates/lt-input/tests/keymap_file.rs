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
    for scheme in [InputScheme::TypeA, InputScheme::TypeB, InputScheme::TypeC] {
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
