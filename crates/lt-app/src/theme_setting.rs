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

#[cfg(test)]
mod tests {
    use lt_settings::native::NativeSettings;

    use super::*;

    #[test]
    fn choices_are_written_in_order_and_a_failed_write_keeps_the_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("settings.toml");
        let file = SettingsFile::new(&path);
        let app = gpui_kit::TestAppContext::single();
        // Without --settings, choices go nowhere.
        app.update(|cx| save(ThemeType::Light, cx));
        app.run_until_parked();
        assert!(!path.exists());

        app.update(|cx| install(path.clone(), cx));
        std::fs::write(&path, "schema_version = 99\n").unwrap();
        app.update(|cx| save(ThemeType::Light, cx));
        app.run_until_parked();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "schema_version = 99\n"
        );

        std::fs::remove_file(&path).unwrap();
        app.update(|cx| {
            for theme in [ThemeType::Light, ThemeType::System, ThemeType::Dark] {
                save(theme, cx);
            }
            save(ThemeType::System, cx);
        });
        app.run_until_parked();
        assert_eq!(file.load().unwrap().settings().theme, ThemeType::System);

        // Quitting closes the queue once it is written; later choices are dropped.
        app.update(|cx| {
            save(ThemeType::Light, cx);
            cx.shutdown();
            save(ThemeType::Dark, cx);
        });
        app.run_until_parked();
        assert_eq!(
            file.load().unwrap().settings(),
            &NativeSettings {
                theme: ThemeType::Light,
                ..NativeSettings::default()
            }
        );
    }
}
