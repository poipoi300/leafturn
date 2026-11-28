//! The `Look` settings in a reader: the density, and a look pack's theme,
//! icons and fonts. The pack's layout and keymap apply only while the
//! settings opt in to each, and neither changes the user's saved settings.

use std::{
    borrow::Cow,
    collections::{HashSet, hash_map::DefaultHasher},
    hash::{Hash as _, Hasher as _},
    sync::Arc,
};

use gpui_kit::{App, AppContext as _, Context, Global, Task, Window};
use lt_command::{Argument, CommandId, InputScheme, InputSettings, Preset, ToggleMode};
use lt_input::{Assignment, Keymap, Overrides, Slot, keymap_file};
use lt_settings::native::LookSettings;
use lt_theme::{Density, FontFile, Layout, LookPack, OptIn};

use super::ReaderView;

/// The look settings a reader follows, and what it made of them.
#[derive(Default)]
pub(super) struct LookState {
    /// The settings as last applied.
    pub(super) settings: LookSettings,
    /// Loads the pack off the main thread. Dropping it abandons the load.
    loading: Option<Task<()>>,
    /// Whether the page list opens, as a layout asks, once the book has one.
    pending_page_list: Option<bool>,
    /// The user's shortcut changes, which win over a pack's keymap.
    pub user_shortcuts: Overrides,
    /// The pack's keymap, while the settings opt in to it.
    pub(super) pack_shortcuts: Option<Overrides>,
    /// Why the pack's keymap is not in use, when it should be.
    pub keymap_note: Option<String>,
}

/// The fonts this process gave the text system, by content, so each
/// registers once however many readers load its pack.
#[derive(Default)]
struct RegisteredFonts(HashSet<u64>);

impl Global for RegisteredFonts {}

/// Gives the text system the fonts it does not have yet.
fn register_fonts(fonts: &[FontFile], cx: &mut App) -> Result<(), String> {
    let registered = cx.default_global::<RegisteredFonts>();
    let mut fresh = Vec::new();
    for font in fonts {
        let mut hasher = DefaultHasher::new();
        font.bytes.hash(&mut hasher);
        let key = hasher.finish();
        if !registered.0.contains(&key) && fresh.iter().all(|(seen, _)| *seen != key) {
            fresh.push((key, font));
        }
    }
    if fresh.is_empty() {
        return Ok(());
    }
    let bytes: Vec<Cow<'static, [u8]>> = fresh
        .iter()
        .map(|(_, font)| Cow::Owned(font.bytes.to_vec()))
        .collect();
    cx.text_system()
        .add_fonts(bytes)
        .map_err(|error| format!("fonts: {error}"))?;
    cx.default_global::<RegisteredFonts>()
        .0
        .extend(fresh.into_iter().map(|(key, _)| key));
    Ok(())
}

/// The user's changes in `keymap`: every slot, drag action and tap-zone grid
/// bound otherwise than its defaults.
pub(super) fn user_overrides(keymap: &Keymap) -> Overrides {
    let mut overrides = Overrides::new(keymap.base());
    for slot in keymap.slots() {
        let assignments = keymap.assignments(slot);
        if assignments != keymap.default_assignments(slot) {
            overrides.set(slot, assignments.to_vec());
        }
        let gestures = keymap.gestures_for(slot);
        if gestures != keymap.default_gestures(slot) {
            overrides.set_gestures(slot, gestures.to_vec());
        }
        let taps = keymap.taps_for(slot);
        if taps != keymap.default_taps(slot) {
            overrides.set_taps(slot, taps.to_vec());
        }
    }
    for (action, key) in keymap.drag_keymap().overrides() {
        overrides.set_drag(action, key);
    }
    if *keymap.tap_grid() != lt_input::TapZoneGrid::neeview() {
        overrides.set_tap_grid(*keymap.tap_grid());
    }
    overrides
}

/// The slots a chosen input scheme binds differently from the pack's, which
/// the pack's own changes do not name, with the keys the scheme gives them.
///
/// The pack's keymap is the base, so its preset sets the reading order and the
/// scheme it names. A user who moved off Type A, the scheme a file without a
/// choice has, chose another scheme on purpose, and that choice is not one of
/// their changes to remember, because it is a preset's own keys. It applies
/// over the pack's scheme wherever the pack's keymap says nothing, with the
/// pack's reading order.
fn chosen_scheme_keys(pack: &Overrides, user: &Overrides) -> Vec<(Slot, Vec<Assignment>)> {
    if user.base.scheme == InputScheme::default() || user.base.scheme == pack.base.scheme {
        return Vec::new();
    }
    let chosen = Preset {
        scheme: user.base.scheme,
        order: pack.base.order,
    };
    let (Ok(chosen), Ok(base)) = (Keymap::preset(chosen), Keymap::preset(pack.base)) else {
        return Vec::new();
    };
    let same = |a: &[Assignment], b: &[Assignment]| {
        a.len() == b.len() && a.iter().all(|assignment| b.contains(assignment))
    };
    chosen
        .slots()
        .filter(|slot| pack.get(*slot).is_none() && user.get(*slot).is_none())
        .filter(|slot| {
            !same(
                chosen.default_assignments(*slot),
                base.default_assignments(*slot),
            )
        })
        .map(|slot| (slot, chosen.default_assignments(slot).to_vec()))
        .collect()
}

/// A pack's keymap with the user's own changes on top. Any trigger, drag key,
/// mouse gesture or tap zone the user bound leaves every pack entry that held
/// it, so the user's binding wins regardless of roster or table order. A
/// scheme the user chose gives its keys where the pack has none; see
/// [`chosen_scheme_keys`].
pub(super) fn layered(pack: &Overrides, user: &Overrides) -> Overrides {
    let taken_triggers: Vec<_> = user
        .iter()
        .flat_map(|(_, assignments)| assignments.iter().map(|assignment| assignment.trigger))
        .collect();
    let taken_gestures: Vec<_> = user
        .gesture_overrides()
        .flat_map(|(_, gestures)| gestures.iter().copied())
        .collect();
    let taken_taps: Vec<_> = user
        .tap_overrides()
        .flat_map(|(_, zones)| zones.iter().copied())
        .collect();
    let taken_drags: Vec<_> = user
        .drag_overrides()
        .filter_map(|(_, key)| key.is_valid().then_some(key))
        .collect();

    let mut layered = Overrides::new(pack.base);
    for (slot, assignments) in chosen_scheme_keys(pack, user) {
        let kept = assignments
            .into_iter()
            .filter(|assignment| !taken_triggers.contains(&assignment.trigger))
            .collect();
        layered.set(slot, kept);
    }
    for (slot, assignments) in pack.iter() {
        let kept = assignments
            .iter()
            .filter(|assignment| !taken_triggers.contains(&assignment.trigger))
            .copied()
            .collect();
        layered.set(slot, kept);
    }
    for (slot, assignments) in user.iter() {
        layered.set(slot, assignments.to_vec());
    }

    for (action, key) in pack.drag_overrides() {
        if key.is_valid() && taken_drags.contains(&key) {
            layered.unbind_drag(action);
        } else {
            layered.set_drag(action, key);
        }
    }
    for (action, key) in user.drag_overrides() {
        layered.set_drag(action, key);
    }

    for (slot, gestures) in pack.gesture_overrides() {
        let kept = gestures
            .iter()
            .filter(|gesture| !taken_gestures.contains(gesture))
            .copied()
            .collect();
        layered.set_gestures(slot, kept);
    }
    for (slot, gestures) in user.gesture_overrides() {
        layered.set_gestures(slot, gestures.to_vec());
    }

    for (slot, zones) in pack.tap_overrides() {
        let kept = zones
            .iter()
            .filter(|zone| !taken_taps.contains(zone))
            .copied()
            .collect();
        layered.set_taps(slot, kept);
    }
    for (slot, zones) in user.tap_overrides() {
        layered.set_taps(slot, zones.to_vec());
    }

    if let Some(grid) = user.tap_grid().or_else(|| pack.tap_grid()) {
        layered.set_tap_grid(grid);
    }
    layered
}

impl ReaderView {
    /// Follows the `Look` settings: the density at once, a new pack once it
    /// has loaded off the main thread, and the pack's layout and keymap as
    /// far as the settings opt in to them.
    pub(super) fn set_look(
        &mut self,
        look: &LookSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = std::mem::replace(&mut self.look.settings, look.clone());
        self.apply_density(look.density);
        if look.pack != previous.pack {
            self.load_look_pack(window, cx);
        } else if look.opt_in != previous.opt_in {
            self.apply_pack_behaviour(previous.opt_in, window, cx);
        }
        cx.notify();
    }

    fn apply_density(&mut self, density: Density) {
        self.appearance.density = density;
        self.page_slider.min_target = density.metrics().slider_target;
    }

    fn load_look_pack(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.look.settings.pack.clone() else {
            self.look.loading = None;
            self.adopt_pack(None, window, cx);
            return;
        };
        self.look.loading = Some(cx.spawn_in(window, async move |view, cx| {
            let opened = cx
                .background_spawn(async move { LookPack::open(&root) })
                .await;
            let _ = view.update_in(cx, |view, window, cx| match opened {
                Ok(pack) => view.adopt_pack(Some(Arc::new(pack)), window, cx),
                // The reader keeps the look it has.
                Err(error) => {
                    view.appearance.diagnostic = Some(format!("Look pack {error}"));
                    cx.notify();
                }
            });
        }));
    }

    /// Uses `pack`'s look, and its behaviour as far as the settings opt in.
    fn adopt_pack(
        &mut self,
        pack: Option<Arc<LookPack>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fonts = pack
            .as_ref()
            .map_or(Ok(()), |pack| register_fonts(pack.fonts(), cx));
        self.appearance.adopt_look(pack, window, cx);
        if let Err(error) = fonts {
            self.appearance.diagnostic = Some(format!("Look pack {error}"));
        }
        self.apply_pack_behaviour(OptIn::default(), window, cx);
        cx.notify();
    }

    /// Uses the pack's keymap while the settings opt in to it, and its layout
    /// when they newly opt in. Opting out of the layout leaves the panels as
    /// they are.
    fn apply_pack_behaviour(
        &mut self,
        previous: OptIn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opt_in = self.look.settings.opt_in;
        let pack = self.appearance.look_pack();
        let layout = pack
            .and_then(|pack| pack.layout(opt_in))
            .copied()
            .filter(|_| !previous.layout);
        self.look.keymap_note = None;
        self.look.pack_shortcuts = pack.and_then(|pack| pack.keymap(opt_in)).and_then(|text| {
            match keymap_file::decode(text) {
                Ok(overrides) => Some(overrides),
                Err(error) => {
                    self.look.keymap_note = Some(format!("keymap.toml: {error}"));
                    None
                }
            }
        });
        self.apply_shortcuts(window, cx);
        // An open palette shows the shortcuts as they are now.
        self.restate_palette(window, cx);
        self.restate_inspector(cx);
        if let Some(layout) = layout {
            self.apply_layout(layout, window, cx);
        }
    }

    /// Rebuilds the keymap: the user's shortcut changes, on top of the pack's
    /// keymap while the settings opt in to it.
    pub(super) fn apply_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pack) = &self.look.pack_shortcuts {
            let overrides = layered(pack, &self.look.user_shortcuts);
            let settings = InputSettings {
                preset: overrides.base,
                ..*self.input.settings()
            };
            match self.input.reconfigure(settings, &overrides) {
                Ok(()) => {
                    self.look.keymap_note = None;
                    self.flush_drag_events(window, cx);
                    self.sync_gesture_hud(window, cx);
                    return;
                }
                Err(error) => self.look.keymap_note = Some(format!("keymap.toml: {error}")),
            }
        }
        let user = self.look.user_shortcuts.clone();
        self.use_shortcuts(&user, window, cx);
    }

    /// Shows or hides the panels a layout names, without saving them.
    fn apply_layout(&mut self, layout: Layout, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(visible) = layout.page_slider {
            self.set_slider_visible(visible, window, cx);
        }
        if let Some(visible) = layout.filmstrip {
            let mode = if visible {
                ToggleMode::On
            } else {
                ToggleMode::Off
            };
            let toggle = CommandId::ToggleFilmstrip
                .spec()
                .invocation(Some(Argument::Toggle(mode)))
                .expect("the filmstrip takes a toggle");
            self.dispatch_filmstrip(toggle, window, cx);
        }
        self.look.pending_page_list = layout.page_list;
        self.follow_pending_layout();
    }

    /// Opens or closes the page list as a layout asked, once the book has a
    /// list to show.
    pub(super) fn follow_pending_layout(&mut self) {
        if self.page_list.listing.is_some()
            && let Some(open) = self.look.pending_page_list.take()
        {
            self.page_list.open = open;
        }
    }
}

#[cfg(test)]
mod tests;
