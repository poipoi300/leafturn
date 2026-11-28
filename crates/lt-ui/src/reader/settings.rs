//! The native settings every reader window shares, and the window that edits
//! them.
//!
//! One [`SettingsModel`] holds the settings and the user's shortcut changes.
//! An edit applies to every open reader at once and is saved sparsely, in
//! edit order, off the UI thread: settings and effect profiles to
//! `settings.toml`, shortcuts to `keymap.toml`.

mod window;

use std::path::{Path, PathBuf};

use gpui_kit::{
    App, AppContext as _, ClickEvent, Context, CursorStyle, Entity, EventEmitter, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Role,
    StatefulInteractiveElement as _, Styled as _, Task, div, px, svg,
};
use lt_command::Preset;
use lt_core::effect::EffectProfiles;
use lt_input::{Overrides, ShortcutEditor};
use lt_settings::{
    keymap::KeymapFile,
    native::{
        NativeSettings, SettingIssue, SettingsFile,
        catalog::{self, Setting, SettingValue},
    },
};

pub(super) use window::style_search;
pub use window::{Section, SettingsWindow};

use super::{
    ReaderView, settings_invocation,
    theme::{Tip, alpha, tooltip},
};

/// A setting was edited. Every reader applies it, even when the stored value
/// did not change, so an explicit choice replaces a session override such as
/// `--theme`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettingEdited(pub &'static Setting);

/// The user's shortcut changes were edited. Every reader rebuilds its keymap
/// from [`SettingsModel::shortcuts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeymapEdited;

/// The effect profiles were edited. Every reader shows its profile as it is
/// now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectsEdited;

/// A change queued for the settings file, applied in the order made.
enum Edit {
    Setting(&'static Setting, SettingValue),
    Effects(EffectProfiles),
}

/// The reader's native settings and shortcuts, and where edits to them are
/// saved.
pub struct SettingsModel {
    settings: NativeSettings,
    file: Option<PathBuf>,
    writer: Option<async_channel::Sender<Edit>>,
    shortcuts: ShortcutEditor,
    keymap_file: Option<PathBuf>,
    keymap_writer: Option<async_channel::Sender<Overrides>>,
    /// Why the last write of `keymap.toml` failed, until one succeeds.
    keymap_save_error: Option<String>,
    /// Takes the keymap writer's results back onto the UI thread.
    keymap_results: Option<Task<()>>,
    /// The keymap of the look pack the readers follow, as they parsed it, while
    /// the settings opt in to it.
    pack_keymap: Option<Overrides>,
}

impl EventEmitter<SettingEdited> for SettingsModel {}

impl EventEmitter<KeymapEdited> for SettingsModel {}

impl EventEmitter<EffectsEdited> for SettingsModel {}

struct Installed(Entity<SettingsModel>);

impl Global for Installed {}

impl SettingsModel {
    /// Shares `settings` with every reader window opened afterwards. With a
    /// file, each edit is written to it in edit order off the UI thread, and
    /// quitting waits for the queued writes within GPUI's shutdown timeout.
    pub fn install(settings: NativeSettings, file: Option<PathBuf>, cx: &mut App) -> Entity<Self> {
        let writer = file.clone().map(|path| {
            let file = SettingsFile::new(path);
            spawn_writer(cx, "settings", None, move |burst: Vec<Edit>| {
                write(&file, &burst)
            })
        });
        let shortcuts = ShortcutEditor::new(&Overrides::new(Preset::default()))
            .expect("the preset's shortcuts are triggers");
        let model = cx.new(|_| Self {
            settings,
            file,
            writer,
            shortcuts,
            keymap_file: None,
            keymap_writer: None,
            keymap_save_error: None,
            keymap_results: None,
            pack_keymap: None,
        });
        cx.set_global(Installed(model.clone()));
        model
    }

    /// The installed model, if any.
    #[must_use]
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<Installed>()
            .map(|Installed(model)| model.clone())
    }

    /// The current settings.
    #[must_use]
    pub fn settings(&self) -> &NativeSettings {
        &self.settings
    }

    /// The file edits are saved to, if any.
    #[must_use]
    pub fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    /// The user's shortcut changes and the keymap they make.
    #[must_use]
    pub fn shortcuts(&self) -> &ShortcutEditor {
        &self.shortcuts
    }

    /// The look pack's keymap the readers follow, if one applies.
    #[must_use]
    pub fn pack_keymap(&self) -> Option<&Overrides> {
        self.pack_keymap.as_ref()
    }

    /// Records the look pack keymap a reader follows, or that none applies,
    /// so that the settings window sees what the readers see.
    pub fn publish_pack_keymap(&mut self, keymap: Option<Overrides>, cx: &mut Context<Self>) {
        if self.pack_keymap != keymap {
            self.pack_keymap = keymap;
            cx.notify();
        }
    }

    /// Why the last write of the shortcuts failed, until a write succeeds.
    #[must_use]
    pub fn keymap_save_error(&self) -> Option<&str> {
        self.keymap_save_error.as_deref()
    }

    /// The file shortcut changes are saved to, if any.
    #[must_use]
    pub fn keymap_file(&self) -> Option<&Path> {
        self.keymap_file.as_deref()
    }

    /// Starts from the user's shortcut changes in `shortcuts`. With a file,
    /// each later change is saved to it off the UI thread, the latest of a
    /// burst once, and quitting waits for the queued save.
    pub fn use_keymap(
        &mut self,
        shortcuts: ShortcutEditor,
        file: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let (results, saved) = async_channel::unbounded::<Result<(), String>>();
        self.keymap_writer = file.clone().map(|path| {
            let file = KeymapFile::new(path);
            spawn_writer(
                cx,
                "shortcuts",
                Some(results),
                move |burst: Vec<Overrides>| {
                    let latest = burst.last().expect("a burst holds an edit");
                    file.save(latest).map_err(|error| error.to_string())
                },
            )
        });
        // Each write's outcome is what the footer reports.
        self.keymap_results = Some(cx.spawn(async move |model, cx| {
            while let Ok(result) = saved.recv().await {
                if model
                    .update(cx, |model, cx| {
                        model.keymap_save_error = result.err();
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        self.keymap_save_error = None;
        self.keymap_file = file;
        self.shortcuts = shortcuts;
        cx.emit(KeymapEdited);
        cx.notify();
    }

    /// Changes the shortcuts for every reader and queues them for saving
    /// when `change` reports a change.
    ///
    /// # Errors
    ///
    /// Returns the editor's refusal, with the shortcuts unchanged.
    pub fn edit_shortcuts<E>(
        &mut self,
        change: impl FnOnce(&mut ShortcutEditor) -> Result<bool, E>,
        cx: &mut Context<Self>,
    ) -> Result<bool, E> {
        let changed = change(&mut self.shortcuts)?;
        // A change that changes nothing still tries again to save what the
        // last failed write could not.
        if (changed || self.keymap_save_error.is_some())
            && let Some(writer) = &self.keymap_writer
        {
            // An unbounded channel only refuses sends after quitting closes it.
            let _ = writer.try_send(self.shortcuts.overrides().clone());
        }
        if changed {
            cx.emit(KeymapEdited);
            cx.notify();
        }
        Ok(changed)
    }

    /// Changes a setting for every reader and queues it for saving.
    ///
    /// # Errors
    ///
    /// Returns the issue loading the file would report for the value, and
    /// leaves the settings unchanged.
    pub fn edit(
        &mut self,
        setting: &'static Setting,
        value: SettingValue,
        cx: &mut Context<Self>,
    ) -> Result<(), SettingIssue> {
        setting.set(&mut self.settings, &value)?;
        if let Some(writer) = &self.writer {
            // An unbounded channel only refuses sends after quitting closes it.
            let _ = writer.try_send(Edit::Setting(setting, value));
        }
        cx.emit(SettingEdited(setting));
        cx.notify();
        Ok(())
    }

    /// Changes the effect profiles for every reader and queues them for
    /// saving when `change` reports a change.
    ///
    /// # Panics
    ///
    /// When the change leaves the profiles invalid. The Effects panel edits
    /// them only through operations that keep them valid.
    pub fn edit_effects(
        &mut self,
        change: impl FnOnce(&mut EffectProfiles) -> bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let profiles = &mut self.settings.effect_profiles;
        if !change(profiles) {
            return false;
        }
        if let Err(error) = profiles.validate() {
            panic!("an effect edit left the profiles invalid: {error}");
        }
        if let Some(writer) = &self.writer {
            // An unbounded channel only refuses sends after quitting closes it.
            let _ = writer.try_send(Edit::Effects(profiles.clone()));
        }
        cx.emit(EffectsEdited);
        cx.notify();
        true
    }
}

/// Records a change the reader made itself, such as a toolbar theme, as an
/// edit of the setting at `path`. Without an installed model nothing is kept.
pub(super) fn remember(path: &str, change: impl FnOnce(&mut NativeSettings), cx: &mut App) {
    let Some(model) = SettingsModel::global(cx) else {
        return;
    };
    let setting = catalog::find(path).expect("the reader remembers catalogued settings");
    model.update(cx, |model, cx| {
        let mut changed = model.settings.clone();
        change(&mut changed);
        model
            .edit(setting, setting.value(&changed), cx)
            .expect("the reader offers only valid values");
    });
}

impl ReaderView {
    /// The toolbar's settings icon, last on the toolbar.
    pub(super) fn settings_button(&self, cx: &Context<Self>) -> impl IntoElement {
        let ink = self.appearance.foreground();
        let metrics = self.appearance.metrics();
        // A look pack may replace the icon and the token that tints it.
        let (icon, tint) = self.appearance.icon(
            lt_theme::Icon::Settings,
            include_bytes!("../../data/icons/settings.svg"),
        );
        let (shortcut, aria) = if cfg!(target_os = "macos") {
            ("Cmd+,", "Meta+,")
        } else {
            ("Ctrl+,", "Control+,")
        };
        div()
            .id("open-settings")
            .track_focus(&self.settings_focus)
            .role(Role::Button)
            .aria_label(crate::i18n::SETTINGS.shared())
            .aria_keyshortcuts(aria)
            .tooltip(tooltip(Tip::new(
                format!("{} · {shortcut}", crate::i18n::SETTINGS.get()),
                &self.appearance,
            )))
            .cursor(CursorStyle::PointingHand)
            .flex_shrink_0()
            .size(px(metrics.control))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .border_2()
            .border_color(ink.opacity(0.0))
            .hover(move |style| style.border_color(ink.opacity(alpha::HOVER_BORDER)))
            .focus_visible(move |style| style.border_color(ink))
            .on_click(cx.listener(|reader, _: &ClickEvent, window, cx| {
                reader.dispatch_settings(settings_invocation(), window, cx);
            }))
            .child(
                svg()
                    .data(icon)
                    .size(px(metrics.icon))
                    .text_color(super::theme::paint(self.appearance.theme.color(tint))),
            )
    }
}

/// Runs `write` on each burst of values sent to the returned channel, in
/// order, off the UI thread. A failure is reported and the next burst tried;
/// each outcome is also sent to `results`.
fn spawn_writer<T: Send + 'static>(
    cx: &mut App,
    what: &'static str,
    results: Option<async_channel::Sender<Result<(), String>>>,
    mut write: impl FnMut(Vec<T>) -> Result<(), String> + Send + 'static,
) -> async_channel::Sender<T> {
    let (sender, edits) = async_channel::unbounded::<T>();
    let writer = cx.background_spawn(async move {
        while let Ok(first) = edits.recv().await {
            // A burst of edits is written once.
            let mut burst = vec![first];
            while let Ok(next) = edits.try_recv() {
                burst.push(next);
            }
            let result = write(burst);
            if let Err(error) = &result {
                eprintln!("Could not save {what} — {error}");
            }
            if let Some(results) = &results {
                // The receiver is gone once the model is.
                let _ = results.try_send(result);
            }
        }
    });
    let mut writer = Some(writer);
    let closing = sender.clone();
    cx.on_app_quit(move |_| {
        closing.close();
        let writer = writer.take();
        async move {
            if let Some(writer) = writer {
                writer.await;
            }
        }
    })
    .detach();
    sender
}

/// Applies edits to the file's current contents, so values edited elsewhere
/// survive. An unreadable file is left for the user to correct.
fn write(file: &SettingsFile, edits: &[Edit]) -> Result<(), String> {
    let mut settings = file
        .load()
        .map_err(|error| error.to_string())?
        .settings()
        .clone();
    for edit in edits {
        match edit {
            Edit::Setting(setting, value) => setting
                .set(&mut settings, value)
                .map_err(|error| error.to_string())?,
            Edit::Effects(profiles) => settings.effect_profiles.clone_from(profiles),
        }
    }
    file.save(&settings).map_err(|error| error.to_string())
}
