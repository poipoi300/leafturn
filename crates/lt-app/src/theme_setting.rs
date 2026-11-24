//! Saves the reader's theme choice to the native settings file.

use std::path::PathBuf;

use gpui_kit::{App, AppContext as _, Global};
use lt_settings::native::SettingsFile;
use lt_ui::reader::ThemeType;

/// Queues choices for the one task that writes them, in choice order.
struct ThemeWriter(async_channel::Sender<ThemeType>);

impl Global for ThemeWriter {}

/// Writes later theme choices to `path` off the UI thread. Quitting waits
/// for the queued writes, within GPUI's shutdown timeout.
pub(super) fn install(path: PathBuf, cx: &mut App) {
    let (sender, choices) = async_channel::unbounded();
    let file = SettingsFile::new(path);
    let writer = cx.background_spawn(async move {
        while let Ok(mut theme) = choices.recv().await {
            // Only the last of a burst of choices needs writing.
            while let Ok(newer) = choices.try_recv() {
                theme = newer;
            }
            if let Err(error) = remember(&file, theme) {
                eprintln!("Could not save the theme — {error}");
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
    cx.set_global(ThemeWriter(sender));
}

/// Queues a choice for saving when a settings file is installed.
pub(super) fn save(theme: ThemeType, cx: &App) {
    if let Some(ThemeWriter(writer)) = cx.try_global::<ThemeWriter>() {
        // An unbounded channel only refuses sends after quitting closes it.
        let _ = writer.try_send(theme);
    }
}

/// Rewrites the file with a new theme and its other values unchanged.
fn remember(file: &SettingsFile, theme: ThemeType) -> Result<(), String> {
    let mut settings = file
        .load()
        .map_err(|error| error.to_string())?
        .settings()
        .clone();
    settings.theme = theme;
    file.save(&settings).map_err(|error| error.to_string())
}
