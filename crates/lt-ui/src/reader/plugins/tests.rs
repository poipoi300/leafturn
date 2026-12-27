use std::fs;
use std::path::PathBuf;

use gpui_kit::{KeyUpEvent, Keystroke, PlatformInput, WindowHandle};
use lt_format_api::{MediaClass, ProviderInfo};
use lt_format_host::plugins::{
    Grant, GrantDiff, ManagerConfig, PayloadHash, PendingReview, PluginDetail, PluginKind,
    RootKind, Roots, SettingsSchema, Store, TrustLevel, WorkerBound,
};
use lt_theme::ThemeType;

use super::*;
use crate::reader::accessibility::tree::AccessKitApp;
use crate::reader::theme::built_in_theme;

const ID: &str = "org.example.netpbm";
const BUILTIN: &str = "org.leafturn.png";

/// A real minisign signature by a key no test trusts, from minisign-verify's
/// documentation.
const FOREIGN_SIGNATURE: &str = "untrusted comment: signature from minisign secret key
RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=
trusted comment: timestamp:1633700835\tfile:test\tprehashed
wLMDjy9FLAuxZ3q4NlEvkgtyhrr0gtTu6KC4KBJdITbbOeAi1zBIYo0v4iTgt8jJpIidRJnp94ABQkJAgAooBQ==";

const SETTINGS: &str = r#"
[[settings]]
key = "sharpen"
label = "Sharpen"
help = "Sharpens small pages."
type = "bool"
default = false

[[settings]]
key = "mode"
label = "Mode"
type = "enum"
choices = ["fast", "exact"]
default = "exact"

[[settings]]
key = "quality"
label = "Quality"
type = "int"
default = 5
min = 1
max = 10

[[settings]]
key = "gamma"
label = "Gamma"
type = "float"
default = 1.0
min = 0.5
max = 2.0

[[settings]]
key = "note"
label = "Note"
type = "string"
default = ""
"#;

fn manifest(id: &str, memory: Option<u32>, extra: &str) -> String {
    let capabilities = memory.map_or_else(String::new, |mib| {
        format!("\n[capabilities]\nmemory-mib = {mib}\n")
    });
    format!(
        r#"schema = 1

[plugin]
id = "{id}"
name = "Netpbm images"
version = "0.1.0"
api = "1.0"
kind = "wasm"
payload = "plugin.wasm"
license = "MIT"
description = "Opens binary PGM and PPM images."
authors = ["A. Author"]
homepage = "https://example.org/netpbm"

[provides]
media = ["still"]
extensions = ["ppm", "pgm"]
{capabilities}{extra}"#
    )
}

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn user(&self) -> PathBuf {
        self.dir.path().join("user")
    }

    fn plugin(&self, folder: &str, manifest: &str, payload: &[u8]) -> PathBuf {
        let dir = self.user().join(folder);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("leafturn-plugin.toml"), manifest).unwrap();
        fs::write(dir.join("LICENSE"), "MIT License\n").unwrap();
        fs::write(dir.join("plugin.wasm"), payload).unwrap();
        dir
    }

    fn manager(&self) -> PluginManager {
        let config = ManagerConfig {
            state_path: Some(self.dir.path().join("plugins.toml")),
            builtins: vec![ProviderInfo {
                id: BUILTIN.into(),
                version: "1".into(),
                media: vec![MediaClass::Still],
                extensions: vec!["png".into()],
            }],
            // The UI never runs a plugin; it only needs the kind runnable.
            runnable: vec![PluginKind::Wasm],
            ..ManagerConfig::new(
                Roots::new([], None, Some(self.user()), None),
                Store::new(self.dir.path().join("store")),
            )
        };
        PluginManager::open(config).unwrap()
    }
}

fn theme() -> ReaderTheme {
    built_in_theme(ThemeType::Dark, true)
}

fn open(
    app: &mut AccessKitApp,
    manager: PluginManager,
) -> (Entity<PluginsModel>, WindowHandle<PluginManagerView>) {
    let model = app.update(|cx| cx.new(|_| PluginsModel::new(manager, Loader::new())));
    let shared = model.clone();
    let window = app.open(move |window, cx| PluginManagerView::new(shared, theme(), window, cx));
    (model, window)
}

/// Presses Enter on what has the keyboard, as a keyboard user activates a
/// control.
fn press<V: 'static>(app: &mut AccessKitApp, window: WindowHandle<V>) {
    app.keys(window, "enter");
    app.input(
        window,
        PlatformInput::KeyUp(KeyUpEvent {
            keystroke: Keystroke::parse("enter").unwrap(),
        }),
    );
}

/// Activates the page's button in `slot` from the keyboard.
fn activate(app: &mut AccessKitApp, window: WindowHandle<PluginManagerView>, slot: usize) {
    app.update_window(window, |view, window, cx| {
        view.buttons[slot].focus(window, cx)
    });
    press(app, window);
}

fn select(app: &mut AccessKitApp, window: WindowHandle<PluginManagerView>, id: &str) {
    app.update_window(window, |view, window, cx| view.select(id, window, cx));
}

fn status(app: &mut AccessKitApp, model: &Entity<PluginsModel>, id: &str) -> PluginStatus {
    app.update(|cx| model.read(cx).manager().status(id).unwrap().clone())
}

fn hash(app: &mut AccessKitApp, model: &Entity<PluginsModel>) -> PayloadHash {
    status(app, model, ID).plugin.unwrap().hash
}

/// The node with `role` and `name` in `window`'s tree.
fn node<V: 'static>(
    app: &mut AccessKitApp,
    window: WindowHandle<V>,
    role: Role,
    name: &str,
) -> crate::reader::accessibility::tree::Accessible {
    app.tree(window)
        .0
        .into_iter()
        .find(|node| node.role == role && node.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("no {role:?} named {name}"))
}

/// What assistive technology reports as focused in `window`.
fn focused<V: 'static>(app: &mut AccessKitApp, window: WindowHandle<V>) -> Option<String> {
    app.tree(window).focused().name.clone()
}

#[test]
fn a_new_plugin_is_off_and_its_page_shows_the_exact_payload_and_request() {
    let fixture = Fixture::new();
    fixture.plugin("netpbm", &manifest(ID, None, ""), b"payload one");
    let mut app = AccessKitApp::new();
    let (model, window) = open(&mut app, fixture.manager());
    let tree = app.tree(window);
    assert_eq!(
        tree.names(Role::ListBoxOption),
        [
            "org.leafturn.png, Built-in, On",
            "Netpbm images, Unsigned Wasm, Off"
        ]
    );
    assert!(
        tree.names(Role::Status).is_empty(),
        "no banner while nothing unsigned runs"
    );

    // The keyboard walks the list, and assistive technology follows the
    // selection.
    app.update_window(window, |view, window, cx| view.list.focus(window, cx));
    app.keys(window, "down");
    assert_eq!(
        app.update(|cx| window.read(cx).unwrap().selected.clone()),
        Some(ID.into())
    );
    assert_eq!(
        focused(&mut app, window).as_deref(),
        Some("Netpbm images, Unsigned Wasm, Off")
    );
    assert_eq!(
        node(&mut app, window, Role::Group, "Asks for")
            .description
            .as_deref(),
        Some("Opens: still. Memory up to 256 MiB")
    );
    let hash = hash(&mut app, &model);
    let tree = app.tree(window);
    let groups = tree.names(Role::Group);
    for fact in [
        format!("Provider ID: {ID}"),
        "Trust: Unsigned Wasm".to_owned(),
        "Signature: None".to_owned(),
        "Payload: Wasm component, 11 bytes".to_owned(),
        format!("SHA-256: {hash}"),
        "License: MIT".to_owned(),
        "Authors: A. Author".to_owned(),
        "Homepage: https://example.org/netpbm".to_owned(),
        "Asks for".to_owned(),
    ] {
        assert!(groups.contains(&fact), "{fact} in {groups:?}");
    }
    assert!(
        groups
            .iter()
            .any(|group| group.starts_with("Folder: ") && group.ends_with("(User)"))
    );
    assert_eq!(
        tree.names(Role::Button),
        ["Enable Netpbm images", "Look for plugins again"]
    );
    for key in ["up", "end", "home"] {
        app.keys(window, key);
    }
    assert_eq!(
        app.update(|cx| window.read(cx).unwrap().selected.clone()),
        Some(BUILTIN.into())
    );
    app.keys(window, "x");

    // Enabling applies the review the page showed, and the banner names the
    // unsigned plugin while it runs.
    app.click(
        window,
        Role::ListBoxOption,
        "Netpbm images, Unsigned Wasm, Off",
    );
    assert_eq!(
        app.update(|cx| window.read(cx).unwrap().selected.clone()),
        Some(ID.into())
    );
    activate(&mut app, window, 0);
    let approval = app.update(|cx| model.read(cx).manager().approval(ID).cloned().unwrap());
    assert_eq!(approval.hash, hash);
    assert!(approval.enabled);
    assert_eq!(
        focused(&mut app, window).as_deref(),
        Some("Netpbm images, Unsigned Wasm, On"),
        "the keyboard returns to the list, which says what changed"
    );
    // A loader without the confined Wasm worker runs Wasm plugins inside
    // Leafturn; with the worker the banner names no place.
    let tree = app.tree(window);
    assert_eq!(
        tree.names(Role::Status),
        [
            "Unsigned plugins are running: Netpbm images (org.example.netpbm, Unsigned Wasm, \
             inside Leafturn)"
        ]
    );
    let confined = Loader::new().with_wasm_worker(
        "/usr/lib/leafturn/lt-wasm-worker".into(),
        WorkerBound::Scope,
    );
    assert_eq!(
        app.update(|cx| banner(model.read(cx).manager(), &confined)),
        Some(
            "Unsigned plugins are running: Netpbm images (org.example.netpbm, Unsigned Wasm)"
                .into()
        )
    );
    assert_eq!(
        tree.names(Role::Button),
        [
            "Turn off Netpbm images",
            "Forget the approval of Netpbm images",
            "Look for plugins again"
        ]
    );
    activate(&mut app, window, 0);
    assert_eq!(
        status(&mut app, &model, ID).activation,
        Activation::Disabled
    );
    activate(&mut app, window, 1);
    assert!(app.update(|cx| model.read(cx).manager().approval(ID).is_none()));
}

#[test]
fn an_update_waits_with_what_it_adds_while_the_approved_version_runs() {
    let fixture = Fixture::new();
    let dir = fixture.plugin("netpbm", &manifest(ID, None, ""), b"payload one");
    let mut app = AccessKitApp::new();
    let (model, window) = open(&mut app, fixture.manager());
    select(&mut app, window, ID);
    let approved = hash(&mut app, &model);
    activate(&mut app, window, 0);

    fs::write(
        dir.join("leafturn-plugin.toml"),
        manifest(ID, Some(512), ""),
    )
    .unwrap();
    fs::write(dir.join("plugin.wasm"), b"payload two").unwrap();
    // "Look for plugins again" finds the update.
    activate(&mut app, window, BUTTONS - 1);
    let pending = status(&mut app, &model, ID);
    let Activation::Pending(PendingReview {
        keeps_running: true,
        approved: kept,
        ..
    }) = &pending.activation
    else {
        panic!("{:?}", pending.activation);
    };
    assert_eq!(*kept, approved);
    let tree = app.tree(window);
    assert!(
        tree.names(Role::ListBoxOption).contains(
            &"Netpbm images, Unsigned Wasm, Update waiting for review; the approved version runs"
                .to_owned()
        )
    );
    assert!(
        tree.names(Role::Group)
            .contains(&"Update waiting for review".to_owned())
    );
    let update = PayloadHash::of(b"payload two");
    assert_eq!(
        pending.pending_lines(),
        [
            format!("New payload: SHA-256 {update}, replacing the approved {approved}"),
            "Memory from 256 to 512 MiB".to_owned(),
            "Until you accept it, the approved version keeps running with what you approved"
                .to_owned(),
        ]
    );
    assert_eq!(
        tree.names(Role::Button),
        [
            "Accept the update to Netpbm images",
            "Turn off Netpbm images",
            "Forget the approval of Netpbm images",
            "Look for plugins again"
        ]
    );

    // A review that no longer matches what is installed is refused, and the
    // page says so.
    app.update_window(window, |view, window, cx| {
        let stale = Review {
            id: ID.into(),
            hash: approved,
            grant: pending.plugin.as_ref().unwrap().requested.clone(),
        };
        view.run(&Action::Accept(stale), window, cx);
    });
    assert_eq!(
        app.tree(window).names(Role::Alert),
        [format!(
            "{ID} changed since it was reviewed; review it again"
        )]
    );
    activate(&mut app, window, 0);
    assert_eq!(status(&mut app, &model, ID).activation, Activation::Enabled);
    assert!(app.tree(window).names(Role::Alert).is_empty());
    assert_eq!(
        app.update(|cx| model.read(cx).manager().approval(ID).unwrap().hash),
        update
    );

    // An update that cannot be accepted can still be turned off, while the
    // approved version keeps running.
    fs::write(
        dir.join("leafturn-plugin.toml"),
        manifest(ID, None, "\n[capabilities]\nrequest = [\"clock\"]\n"),
    )
    .unwrap();
    activate(&mut app, window, BUTTONS - 1);
    assert!(status(&mut app, &model, ID).is_active());
    let tree = app.tree(window);
    assert_eq!(
        tree.names(Role::Alert),
        ["Asks for `clock`, which this version of Leafturn does not provide"]
    );
    assert_eq!(
        tree.names(Role::Button),
        [
            "Turn off Netpbm images",
            "Forget the approval of Netpbm images",
            "Look for plugins again"
        ]
    );
}

#[test]
fn a_blocked_plugin_offers_no_way_on_and_built_ins_turn_off() {
    let fixture = Fixture::new();
    fixture.plugin("fake", &manifest("org.leafturn.fake", None, ""), b"payload");
    let foreign = fixture.plugin(
        "signed",
        &manifest("org.example.signed", None, ""),
        b"other",
    );
    fs::write(
        foreign.join("leafturn-plugin.toml.minisig"),
        FOREIGN_SIGNATURE,
    )
    .unwrap();
    let broken = fixture.plugin(
        "broken",
        &manifest("org.example.broken", None, ""),
        b"broken",
    );
    fs::write(
        broken.join("leafturn-plugin.toml.minisig"),
        "not a signature",
    )
    .unwrap();
    let native = manifest(
        "org.example.native",
        None,
        "\n[capabilities]\nrequest = [\"fd\"]\n",
    )
    .replace("kind = \"wasm\"", "kind = \"native\"");
    fixture.plugin("native", &native, b"worker");
    let mut app = AccessKitApp::new();
    let (model, window) = open(&mut app, fixture.manager());

    select(&mut app, window, "org.example.broken");
    assert!(
        app.tree(window)
            .names(Role::Group)
            .contains(&"Signature: Present but rejected".to_owned())
    );
    select(&mut app, window, "org.example.native");
    let tree = app.tree(window);
    if lt_format_host::plugins::Loader::supports_native_plugins() {
        assert_eq!(
            tree.names(Role::Note),
            [
                "Leafturn starts the approved copy of a native plugin and applies \
              system restrictions and your memory limit before it runs. Enable native plugins only \
              from publishers you trust."
            ]
        );
        assert_eq!(
            tree.names(Role::Alert),
            ["This Leafturn does not run native plugins"]
        );
    } else if cfg!(any(target_os = "macos", windows)) {
        assert!(tree.names(Role::Note).is_empty());
        assert_eq!(
            tree.names(Role::Alert),
            [
                "Native workers have process isolation only on this platform. Third-party native plugins are disabled."
            ]
        );
    }

    select(&mut app, window, "org.leafturn.fake");
    let tree = app.tree(window);
    assert_eq!(
        tree.names(Role::Alert),
        [
            "Only plugins signed by a key Leafturn ships may use org.leafturn or IDs under org.leafturn."
        ]
    );
    assert_eq!(tree.names(Role::Button), ["Look for plugins again"]);
    select(&mut app, window, "org.example.signed");
    assert!(
        app.tree(window)
            .names(Role::Group)
            .contains(&"Signature: Signed by a key you have not trusted".to_owned())
    );

    select(&mut app, window, BUILTIN);
    let tree = app.tree(window);
    assert!(
        tree.names(Role::Group)
            .contains(&"Source: Built into Leafturn".to_owned())
    );
    assert_eq!(
        tree.names(Role::Button),
        ["Turn off org.leafturn.png", "Look for plugins again"]
    );
    activate(&mut app, window, 0);
    assert!(!app.update(|cx| model.read(cx).manager().builtin_enabled(BUILTIN)));
    assert_eq!(
        app.tree(window).names(Role::Button),
        ["Turn on org.leafturn.png", "Look for plugins again"]
    );
    activate(&mut app, window, 0);
    assert!(app.update(|cx| model.read(cx).manager().builtin_enabled(BUILTIN)));

    // A plugin that goes away takes its page with it.
    select(&mut app, window, "org.example.signed");
    fs::remove_dir_all(foreign).unwrap();
    activate(&mut app, window, BUTTONS - 1);
    assert_eq!(
        app.update(|cx| window.read(cx).unwrap().selected.clone()),
        Some(BUILTIN.into())
    );
}

#[test]
fn a_manager_with_no_providers_says_so() {
    let fixture = Fixture::new();
    let config = ManagerConfig {
        runnable: vec![PluginKind::Wasm],
        ..ManagerConfig::new(
            Roots::new([], None, Some(fixture.user()), None),
            Store::new(fixture.dir.path().join("store")),
        )
    };
    let mut app = AccessKitApp::new();
    let (_, window) = open(&mut app, PluginManager::open(config).unwrap());
    assert_eq!(
        app.tree(window).names(Role::Status),
        ["No format providers"]
    );
    app.update_window(window, |view, window, cx| view.list.focus(window, cx));
    app.keys(window, "down");
    assert_eq!(
        app.update(|cx| window.read(cx).unwrap().selected.clone()),
        None
    );
}

#[test]
fn settings_render_by_type_and_save_within_their_bounds() {
    let fixture = Fixture::new();
    fixture.plugin("netpbm", &manifest(ID, None, SETTINGS), b"payload");
    fs::write(
        fixture.dir.path().join("plugins.toml"),
        format!("schema = 1\n\n[settings.\"{ID}\"]\nquality = 99\n"),
    )
    .unwrap();
    let mut app = AccessKitApp::new();
    let (model, window) = open(&mut app, fixture.manager());
    select(&mut app, window, ID);
    let value = |app: &mut AccessKitApp, key: &str| {
        app.update(|cx| {
            model
                .read(cx)
                .manager()
                .settings(ID)
                .unwrap()
                .get(key)
                .cloned()
                .unwrap()
        })
    };
    let tree = app.tree(window);
    assert_eq!(tree.names(Role::Switch), ["Sharpen"]);
    assert_eq!(tree.names(Role::RadioGroup), ["Mode"]);
    assert_eq!(tree.names(Role::RadioButton), ["fast", "exact"]);
    assert_eq!(
        tree.names(Role::Alert),
        ["The saved quality was ignored: 99 is outside 1..=10"]
    );

    // The switch and the choices save at once.
    app.update_window(window, |view, window, cx| {
        view.controls[0].focus.focus(window, cx)
    });
    app.keys(window, "space");
    app.input(
        window,
        PlatformInput::KeyUp(KeyUpEvent {
            keystroke: Keystroke::parse("space").unwrap(),
        }),
    );
    assert_eq!(value(&mut app, "sharpen"), SettingValue::Bool(true));
    app.click(window, Role::RadioButton, "fast");
    assert_eq!(value(&mut app, "mode"), SettingValue::Text("fast".into()));
    // The group's arrows move the choice, and stop at either end.
    app.update_window(window, |view, window, cx| {
        view.controls[1].focus.focus(window, cx)
    });
    assert_eq!(focused(&mut app, window).as_deref(), Some("fast"));
    app.keys(window, "right");
    assert_eq!(value(&mut app, "mode"), SettingValue::Text("exact".into()));
    app.keys(window, "down x up left");
    assert_eq!(value(&mut app, "mode"), SettingValue::Text("fast".into()));

    // A number field saves on Enter, within its bounds.
    let typed = |app: &mut AccessKitApp, index: usize, text: &str| {
        app.update_window(window, |view, window, cx| {
            let field = view.controls[index].field.clone().unwrap();
            field.update(cx, |field, cx| {
                field.set_value(text.to_owned(), window, cx);
                field.focus(window, cx);
            });
        });
        app.keys(window, "enter");
    };
    typed(&mut app, 2, "7");
    assert_eq!(value(&mut app, "quality"), SettingValue::Int(7));
    typed(&mut app, 2, "11");
    assert_eq!(
        app.tree(window).names(Role::Alert),
        ["Quality: 11 is outside 1..=10"]
    );
    assert_eq!(value(&mut app, "quality"), SettingValue::Int(7));
    typed(&mut app, 2, "seven");
    assert_eq!(
        app.tree(window).names(Role::Alert),
        ["Quality: `seven` is not a whole number"]
    );
    // The value in effect, retyped, clears the refusal and the field shows
    // it as saved.
    typed(&mut app, 2, " 7 ");
    assert!(app.tree(window).names(Role::Alert).is_empty());
    let shown = app.update_window(window, |view, _, cx| {
        view.controls[2]
            .field
            .as_ref()
            .unwrap()
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(shown, "7");
    typed(&mut app, 3, "1.5");
    assert_eq!(value(&mut app, "gamma"), SettingValue::Float(1.5));
    typed(&mut app, 3, "much");
    assert_eq!(
        app.tree(window).names(Role::Alert),
        ["Gamma: `much` is not a number"]
    );
    typed(&mut app, 4, "  spaced  ");
    assert_eq!(
        value(&mut app, "note"),
        SettingValue::Text("  spaced  ".into())
    );

    // Every changed setting can be reset to its default.
    let resets: Vec<String> = app
        .tree(window)
        .names(Role::Button)
        .into_iter()
        .filter(|name| name.starts_with("Reset"))
        .collect();
    assert_eq!(
        resets,
        [
            "Reset Sharpen to off",
            "Reset Mode to exact",
            "Reset Quality to 5",
            "Reset Gamma to 1",
            "Reset Note to empty"
        ]
    );
    app.update_window(window, |view, window, cx| {
        view.controls[2].reset.focus(window, cx)
    });
    press(&mut app, window);
    assert_eq!(value(&mut app, "quality"), SettingValue::Int(5));
    assert!(
        app.update_window(window, |view, window, cx| {
            view.controls[2].target(cx).is_focused(window)
        }),
        "the keyboard stays on the setting the reset button left"
    );
    let shown = app.update_window(window, |view, _, cx| {
        view.controls[2]
            .field
            .as_ref()
            .unwrap()
            .read(cx)
            .value()
            .to_string()
    });
    assert_eq!(shown, "5");

    // A setting that is now a choice gets a choice group.
    fs::write(
        fixture.user().join("netpbm/leafturn-plugin.toml"),
        manifest(
            ID,
            None,
            &SETTINGS.replace(
                "type = \"int\"\ndefault = 5\nmin = 1\nmax = 10",
                "type = \"enum\"\nchoices = [\"low\", \"high\"]\ndefault = \"low\"",
            ),
        ),
    )
    .unwrap();
    activate(&mut app, window, BUTTONS - 1);
    assert!(app.update(|cx| window.read(cx).unwrap().controls[2].field.is_none()));
    assert_eq!(
        app.tree(window).names(Role::RadioGroup),
        ["Mode", "Quality"]
    );

    // Another plugin's page has its own controls.
    select(&mut app, window, BUILTIN);
    assert!(app.update(|cx| window.read(cx).unwrap().controls.is_empty()));
}

#[test]
fn the_keyboard_scrolls_what_it_reaches_into_view() {
    let fixture = Fixture::new();
    let settings: String = (0..24)
        .map(|index| {
            format!(
                "\n[[settings]]\nkey = \"s{index}\"\nlabel = \"Setting {index}\"\ntype = \"bool\"\ndefault = false\n"
            )
        })
        .collect();
    fixture.plugin("netpbm", &manifest(ID, None, &settings), b"payload");
    let mut app = AccessKitApp::new();
    let (_, window) = open(&mut app, fixture.manager());
    select(&mut app, window, ID);
    let last = node(&mut app, window, Role::Switch, "Setting 23")
        .bounds
        .unwrap();
    assert!(last.y0 > 800.0, "below the window at first: {last:?}");
    // The row scrolls into view on the frame after the focus moves.
    app.update_window(window, |view, window, cx| {
        view.controls[23].focus.focus(window, cx)
    });
    app.frame();
    let last = node(&mut app, window, Role::Switch, "Setting 23")
        .bounds
        .unwrap();
    assert!(last.y0 >= 0.0 && last.y1 <= 800.0, "{last:?}");
    app.update_window(window, |view, window, cx| view.buttons[0].focus(window, cx));
    app.frame();
    let button = node(&mut app, window, Role::Button, "Enable Netpbm images")
        .bounds
        .unwrap();
    assert!(button.y0 >= 0.0 && button.y1 <= 800.0, "{button:?}");

    // The list scrolls to the selection too.
    for index in 0..30 {
        fixture.plugin(
            &format!("p{index:02}"),
            &manifest(&format!("org.example.p{index:02}"), None, ""),
            b"payload",
        );
    }
    activate(&mut app, window, BUTTONS - 1);
    let rows = |app: &mut AccessKitApp| -> Vec<gpui_kit::accesskit::Rect> {
        app.tree(window)
            .0
            .into_iter()
            .filter(|node| node.role == Role::ListBoxOption)
            .filter_map(|node| node.bounds)
            .collect()
    };
    let last = *rows(&mut app).last().unwrap();
    assert!(last.y0 > 800.0, "below the window at first: {last:?}");
    app.update_window(window, |view, window, cx| view.list.focus(window, cx));
    app.keys(window, "end");
    let last = *rows(&mut app).last().unwrap();
    assert!(last.y0 >= 0.0 && last.y1 <= 800.0, "{last:?}");
    app.keys(window, "home");
    let first = rows(&mut app)[0];
    assert!(first.y0 >= 0.0, "{first:?}");
}

#[test]
fn open_with_pins_an_extension_or_one_book() {
    let fixture = Fixture::new();
    fixture.plugin("netpbm", &manifest(ID, None, ""), b"payload");
    let mut app = AccessKitApp::new();
    let (model, manager_window) = open(&mut app, fixture.manager());
    select(&mut app, manager_window, ID);
    activate(&mut app, manager_window, 0);

    let picker = |app: &mut AccessKitApp, target: OpenWithTarget| {
        let model = model.clone();
        app.open(move |_, cx| OpenWithPicker::new(model, target, &theme(), cx))
    };
    let window = picker(&mut app, OpenWithTarget::Extension("ppm".into()));
    let tree = app.tree(window);
    assert_eq!(tree.names(Role::RadioGroup), ["Open .ppm files with"]);
    assert_eq!(
        tree.names(Role::RadioButton),
        [
            "Automatically: the provider that recognises it best",
            "Netpbm images (Unsigned Wasm), lists .ppm",
            "org.leafturn.png (Built-in)"
        ]
    );
    app.click(
        window,
        Role::RadioButton,
        "Netpbm images (Unsigned Wasm), lists .ppm",
    );
    assert_eq!(
        app.update(|cx| model
            .read(cx)
            .manager()
            .extension_pin("ppm")
            .map(str::to_owned)),
        Some(ID.into())
    );
    app.click(
        window,
        Role::RadioButton,
        "Automatically: the provider that recognises it best",
    );
    assert_eq!(
        app.update(|cx| model
            .read(cx)
            .manager()
            .extension_pin("ppm")
            .map(str::to_owned)),
        None
    );
    app.update_window(window, |picker, window, cx| picker.focus.focus(window, cx));
    app.keys(window, "down");
    assert_eq!(
        app.update(|cx| model
            .read(cx)
            .manager()
            .extension_pin("ppm")
            .map(str::to_owned)),
        Some(ID.into())
    );
    app.keys(window, "right down");
    assert_eq!(
        app.update(|cx| model
            .read(cx)
            .manager()
            .extension_pin("ppm")
            .map(str::to_owned)),
        Some(BUILTIN.into())
    );
    app.keys(window, "up left left x");
    assert_eq!(
        app.update(|cx| model
            .read(cx)
            .manager()
            .extension_pin("ppm")
            .map(str::to_owned)),
        None
    );

    let book = "/books/scan.cbz";
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model.change(|manager| manager.pin_extension("ppm", Some(BUILTIN)), cx)
        })
    })
    .unwrap();
    let window = picker(
        &mut app,
        OpenWithTarget::Book {
            key: book.into(),
            extension: "ppm".into(),
        },
    );
    let tree = app.tree(window);
    assert_eq!(tree.names(Role::RadioGroup), [format!("Open {book} with")]);
    assert_eq!(
        tree.names(Role::RadioButton)[0],
        "As other .ppm files: org.leafturn.png"
    );
    app.update_window(window, |picker, _, cx| picker.choose(Some(ID), cx));
    assert_eq!(
        app.update(|cx| model.read(cx).manager().book_pin(book).map(str::to_owned)),
        Some(ID.into())
    );
    // Turned off, the chosen plugin still shows as the choice.
    app.update(|cx| {
        model.update(cx, |model, cx| {
            model.change(|manager| manager.disable(ID), cx)
        })
    })
    .unwrap();
    app.frame();
    assert_eq!(
        app.tree(window).names(Role::RadioButton),
        [
            "As other .ppm files: org.leafturn.png",
            "org.leafturn.png (Built-in)",
            "Netpbm images, not available now"
        ]
    );
    app.update_window(window, |picker, window, cx| picker.focus.focus(window, cx));
    assert_eq!(
        focused(&mut app, window).as_deref(),
        Some("Netpbm images, not available now")
    );
    app.keys(window, "up");
    assert_eq!(
        app.update(|cx| model.read(cx).manager().book_pin(book).map(str::to_owned)),
        Some(BUILTIN.into())
    );

    let window = picker(&mut app, OpenWithTarget::Extension("no good".into()));
    app.update_window(window, |picker, _, cx| picker.choose(Some(ID), cx));
    assert_eq!(
        app.tree(window).names(Role::Alert),
        ["`no good` is not a file extension"]
    );
}

#[test]
fn an_update_whose_approved_payload_is_gone_runs_nothing() {
    let detail = PluginDetail {
        kind: PluginKind::Native,
        dir: PathBuf::from("/plugins/worker"),
        root: RootKind::System,
        hash: PayloadHash::of(b"new"),
        payload_bytes: 3,
        requested: Grant::new([MediaClass::Still], [], 1024),
        license: "MIT".into(),
        description: String::new(),
        authors: Vec::new(),
        homepage: None,
        signer: Some("Example Co".into()),
        foreign_signature: false,
        settings: SettingsSchema::default(),
        problems: Vec::new(),
    };
    let status = PluginStatus {
        id: "org.example.worker".into(),
        name: "Worker".into(),
        version: "2".into(),
        trust: TrustLevel::Signed,
        activation: Activation::Pending(PendingReview {
            approved: PayloadHash::of(b"old"),
            approved_trust: TrustLevel::UserNative,
            approved_grant: Grant::new([MediaClass::Still], [], 1024),
            keeps_running: false,
            payload_changed: false,
            added: GrantDiff::default(),
        }),
        media: vec![MediaClass::Still],
        extensions: Vec::new(),
        plugin: Some(detail),
    };
    assert_eq!(
        status.activation.label(),
        "Update waiting for review; nothing runs"
    );
    assert_eq!(
        status.pending_lines(),
        [
            "Approved as Unsigned native; the update is Signed",
            "The approved version is gone or cannot run here, so nothing runs until you accept the update"
        ]
    );
    let facts = status.facts();
    assert!(facts.contains(&("Signature", "Signed by Example Co".into())));
    assert!(facts.contains(&("Payload", "native worker, 3 bytes".into())));
    assert!(
        !facts
            .iter()
            .any(|(label, _)| *label == "Authors" || *label == "Homepage")
    );
    assert_eq!(Activation::Blocked.label(), "Blocked");
    assert_eq!(Typed::of(&SettingKind::Bool), None);
}
