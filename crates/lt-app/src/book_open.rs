//! Window-local book replacement and native reader options.

use std::{
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

use gpui_kit::{App, AppContext, Context, KeyBinding, PathPromptOptions, Window, WindowHandle};
use lt_format_host::{book::is_still, still::StillPolicy};
use lt_settings::native::{LoadOutcome, NativeSettings, SettingsFile};
use lt_ui::reader::{ReaderOptions, ReaderView, ThemeSource, settings::SettingsModel};

use super::{
    OpenOptions, ReaderBook, extension_is, open, reader_policy, still_version, stills, theme_source,
};

gpui_kit::actions!(leafturn, [OpenBookFile, OpenBookFolder]);

#[derive(Clone, Default)]
pub(super) struct ReaderLaunch {
    book: OpenOptions,
    still: StillPolicy,
    theme: ThemeSource,
    settings: NativeSettings,
    /// Where settings edits are saved, from `--settings`.
    settings_path: Option<PathBuf>,
}

impl ReaderLaunch {
    pub fn from_args(args: &clap::ArgMatches) -> Result<Self, lt_settings::native::LoadError> {
        let settings_path = args.get_one::<PathBuf>("settings").cloned();
        let settings = match &settings_path {
            Some(path) => load_settings(path)?,
            None => NativeSettings::default(),
        };
        let book = OpenOptions::from_args(args);
        let mut settings = settings;
        // `--hide-page-loading` is a session choice, like `--theme`: it is not
        // saved, and the settings window replaces it.
        if !book.reader.show_loading {
            settings.loading_page_visible = false;
        }
        Ok(Self {
            book,
            still: reader_policy(args),
            theme: theme_source(args).unwrap_or_else(|| settings.theme.into()),
            settings,
            settings_path,
        })
    }

    pub fn supports(&self, path: &Path) -> bool {
        path.is_dir()
            || self.book.zip.matches(path)
            || extension_is(path, "cbr")
            || is_still(&stills(self.still.clone()), path)
    }

    /// Binds the open shortcuts and shares the settings with every window,
    /// saving edits when a settings file was given.
    pub fn bind_open(&self, cx: &mut App) {
        SettingsModel::install(self.settings.clone(), self.settings_path.clone(), cx);
        let (open_file, open_folder) = if cfg!(target_os = "macos") {
            ("cmd-o", "cmd-shift-o")
        } else {
            ("ctrl-o", "ctrl-shift-o")
        };
        cx.bind_keys([
            KeyBinding::new(open_file, OpenBookFile, None),
            KeyBinding::new(open_folder, OpenBookFolder, None),
        ]);
        let files = self.clone();
        let folders = self.clone();
        cx.on_action(move |_: &OpenBookFile, cx| files.prompt(false, cx));
        cx.on_action(move |_: &OpenBookFolder, cx| folders.prompt(true, cx));
    }

    fn prompt(&self, directory: bool, cx: &mut App) {
        let Some(window) = cx
            .active_window()
            .and_then(|handle| handle.downcast::<ReaderView>())
        else {
            return;
        };
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: !directory,
            directories: directory,
            multiple: false,
            prompt: None,
        });
        let launch = self.clone();
        cx.spawn(async move |cx| match picked.await {
            Ok(Ok(Some(paths))) => {
                if let Some(path) = paths.into_iter().next() {
                    let _ = launch.replace(path, window, cx);
                }
            }
            Ok(Err(error)) => eprintln!("Could not choose a book — {error}"),
            Ok(Ok(None)) | Err(_) => {}
        })
        .detach();
    }

    fn replace(
        mut self,
        path: PathBuf,
        handle: WindowHandle<ReaderView>,
        cx: &mut impl AppContext,
    ) -> gpui_kit::Result<()> {
        if !self.supports(&path) {
            eprintln!("Unsupported book {}", path.display());
            return Ok(());
        }
        handle.update(cx, |reader, window, cx| {
            let (book, previous) = reader.release_book(window, cx);
            self.settings.current_book = book;
            self.theme = reader.theme_source();
            let theme_file = reader.theme_file().map(Path::to_path_buf);
            window.replace_root(cx, |window, cx| {
                let mut next = self.reader(path, window, cx);
                next.inherit_book_transform(previous);
                if let Some(file) = theme_file {
                    next.attach_theme_file(file, cx);
                }
                next
            });
        })
    }

    fn options(&self) -> ReaderOptions {
        ReaderOptions {
            book: self.settings.settings_for_open(None, false),
            transforms: self.settings.view_transforms,
            background: self.settings.background,
            page_end_action: self.settings.page_end_action,
            show_loading: self.settings.loading_page_visible,
            loading_style: self.settings.loading_style,
            ..self.book.reader.clone()
        }
    }

    /// The settings as edited since launch, keeping this window's current
    /// book values for Continue.
    fn edited(mut self, cx: &App) -> Self {
        if let Some(model) = SettingsModel::global(cx) {
            let current = self.settings.current_book.clone();
            self.settings = model.read(cx).settings().clone();
            self.settings.current_book = current;
        }
        self
    }

    pub fn reader(
        self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<ReaderView>,
    ) -> ReaderView {
        let this = self.edited(cx);
        let theme = this.theme.clone();
        let mut reader = ReaderView::with_scheduled_loader(
            title(&path),
            this.options(),
            this.book.decode,
            move || {
                let provider = still_version(&this.still);
                let book = open(&path, &this.book, stills(this.still.clone()))?;
                let count = NonZeroUsize::new(book.count())
                    .ok_or("This folder has no supported image pages")?;
                Ok((
                    count,
                    ReaderBook {
                        book,
                        policy: this.still,
                        provider,
                    },
                ))
            },
            window,
            cx,
        );
        reader.select_theme(theme, window, cx);
        reader
    }
}

fn load_settings(path: &Path) -> Result<NativeSettings, lt_settings::native::LoadError> {
    let loaded = SettingsFile::new(path).load()?;
    if let LoadOutcome::Recovered {
        primary_error: Some(error),
        ..
    } = &loaded
    {
        eprintln!("{error}. Using the previous settings copy.");
    }
    Ok(loaded.settings().clone())
}

pub(super) fn title(path: &Path) -> String {
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    format!("Leafturn — {}", name.replace(char::is_control, "�"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_core::{
        book_setting::{AutoRotate, PageMode, SelectMode},
        reading::PageEndAction,
        view_transform::TransformCenter,
    };

    #[test]
    fn command_line_settings_supply_book_rotation_and_view_preferences() {
        let directory = tempfile::tempdir().unwrap();
        let settings = directory.path().join("settings.toml");
        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--settings".as_ref(),
                settings.as_os_str(),
                "--low-memory".as_ref(),
                "--hide-page-loading".as_ref(),
                "book.cbz".as_ref(),
            ])
            .unwrap();
        std::fs::write(&settings, "schema_version = 3").unwrap();
        assert!(ReaderLaunch::from_args(&args).is_err());
        std::fs::write(
            &settings,
            r#"
schema_version = 1
[BookSetting]
default_source = "neeview-46.3-book-setting-config"
AutoRotate = "ForcedLeft"
[View]
default_source = "neeview-46.3-view-config"
RotateCenter = "Cursor"
IsKeepAngle = true
IsKeepAngleBooks = true
[Book]
default_source = "neeview-46.3-book-config"
PageEndAction = "Loop"
"#,
        )
        .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        assert_eq!(launch.options().book.auto_rotate, AutoRotate::ForcedLeft);
        assert!(!launch.options().show_loading);
        assert_eq!(launch.options().page_end_action, PageEndAction::Loop);
        assert_eq!(launch.book.decode, lt_sched::still::Limits::low_memory());
        let view = launch.options().transforms;
        assert_eq!(view.rotate_center, TransformCenter::Cursor);
        assert!(view.keep_angle && view.keep_angle_books);

        std::fs::copy(&settings, directory.path().join("settings.toml.previous")).unwrap();
        std::fs::write(&settings, "schema_version = 3").unwrap();
        let recovered = ReaderLaunch::from_args(&args).unwrap();
        assert_eq!(recovered.options().book.auto_rotate, AutoRotate::ForcedLeft);
        assert_eq!(recovered.options().transforms, view);
    }

    #[test]
    fn the_loading_placeholder_comes_from_the_file_and_the_flag_hides_it_for_a_session() {
        use lt_core::notice::ShowMessageStyle;

        let directory = tempfile::tempdir().unwrap();
        let settings = directory.path().join("settings.toml");
        let launch_with = |file: &str, flags: &[&str]| {
            std::fs::write(&settings, format!("schema_version = 1\n{file}")).unwrap();
            let args = super::super::arguments()
                .try_get_matches_from(
                    [
                        "lt-app",
                        "--settings",
                        settings.to_str().unwrap(),
                        "book.cbz",
                    ]
                    .into_iter()
                    .chain(flags.iter().copied()),
                )
                .unwrap();
            ReaderLaunch::from_args(&args).unwrap()
        };
        let options = |launch: &ReaderLaunch| {
            let options = launch.options();
            (options.show_loading, options.loading_style)
        };
        // NeeView's defaults without a file entry.
        let launch = launch_with("", &[]);
        assert_eq!(options(&launch), (true, ShowMessageStyle::Normal));
        // The file's values.
        let launch = launch_with(
            "[Performance]\ndefault_source = \"neeview-46.3-performance-config\"\n\
             IsLoadingPageVisible = false\n\
             [Notice]\ndefault_source = \"neeview-46.3-notice-config\"\n\
             NowLoadingShowMessageStyle = \"TinyIconOnly\"\n",
            &[],
        );
        assert_eq!(options(&launch), (false, ShowMessageStyle::TinyIconOnly));
        // The flag hides it for the session, and leaves the style alone.
        let launch = launch_with("", &["--hide-page-loading"]);
        assert_eq!(options(&launch), (false, ShowMessageStyle::Normal));
        assert!(!launch.settings.loading_page_visible);
    }

    #[test]
    fn theme_choices_are_saved_and_survive_a_restart_and_a_new_book() {
        let directory = tempfile::tempdir().unwrap();
        let settings = directory.path().join("settings.toml");
        std::fs::write(
            &settings,
            "schema_version = 1\n[BookSetting]\ndefault_source = \"neeview-46.3-book-setting-config\"\nAutoRotate = \"ForcedLeft\"\n",
        )
        .unwrap();
        let launch_with = |options: &[&str]| {
            let args = super::super::arguments()
                .try_get_matches_from(
                    [
                        "lt-app",
                        "--settings",
                        settings.to_str().unwrap(),
                        "book.cbz",
                    ]
                    .into_iter()
                    .chain(options.iter().copied()),
                )
                .unwrap();
            ReaderLaunch::from_args(&args).unwrap()
        };
        let launch = launch_with(&[]);
        assert_eq!(launch.theme, ThemeSource::Dark);

        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz");
        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(source.clone(), launch.clone(), cx).unwrap()
        });
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        app.simulate_keystrokes(window.into(), "t");
        app.run_until_parked();
        let saved = SettingsFile::new(&settings).load().unwrap();
        assert!(matches!(saved, LoadOutcome::Primary(_)));
        assert_eq!(saved.settings().theme, lt_ui::reader::ThemeType::System);
        assert_eq!(
            saved.settings().current_book.auto_rotate,
            AutoRotate::ForcedLeft
        );

        // A replacement book keeps the window's current theme.
        app.update(|cx| launch.clone().replace(source.clone(), window, cx))
            .unwrap();
        app.run_until_parked();
        app.update(|cx| {
            assert_eq!(window.read(cx).unwrap().theme_source(), ThemeSource::System);
        });

        assert_eq!(launch_with(&[]).theme, ThemeSource::System);

        assert_eq!(launch_with(&["--theme", "light"]).theme, ThemeSource::Light);
        assert_eq!(launch_with(&["--safe-theme"]).theme, ThemeSource::Safe);
    }

    #[test]
    fn settings_edits_reach_the_next_book_and_the_file() {
        use lt_settings::native::catalog::{self, SettingValue};
        use lt_ui::reader::BackgroundMode;

        let directory = tempfile::tempdir().unwrap();
        let settings = directory.path().join("settings.toml");
        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--settings".as_ref(),
                settings.as_os_str(),
                "book.cbz".as_ref(),
            ])
            .unwrap();
        let mut launch = ReaderLaunch::from_args(&args).unwrap();
        launch.settings.current_book.auto_rotate = AutoRotate::ForcedLeft;
        let app = gpui_kit::TestAppContext::single();
        app.update(|cx| {
            launch.bind_open(cx);
            let model = SettingsModel::global(cx).unwrap();
            assert_eq!(model.read(cx).file(), Some(settings.as_path()));
            model.update(cx, |model, cx| {
                for (path, value) in [
                    ("BookSettingDefault.PageMode", "WidePage"),
                    ("BookSettingPolicy.PageMode", "Default"),
                    ("View.RotateCenter", "Cursor"),
                    ("Background.BackgroundType", "White"),
                ] {
                    let setting = catalog::find(path).unwrap();
                    model
                        .edit(setting, SettingValue::Text(value.into()), cx)
                        .unwrap();
                }
            });
            // Before any edit is read, the launch keeps its own values.
            assert_eq!(launch.options().book.page_mode, PageMode::SinglePage);
            let options = launch.clone().edited(cx).options();
            assert_eq!(options.book.page_mode, PageMode::WidePage);
            assert_eq!(options.transforms.rotate_center, TransformCenter::Cursor);
            assert_eq!(options.background, BackgroundMode::White);
            // Continue still reads this window's current book.
            assert_eq!(options.book.auto_rotate, AutoRotate::ForcedLeft);
        });
        app.run_until_parked();
        let saved = SettingsFile::new(&settings).load().unwrap();
        assert_eq!(saved.settings().default_book.page_mode, PageMode::WidePage);
        assert_eq!(saved.settings().background, BackgroundMode::White);
        // The file never held the window's current book values.
        assert_eq!(saved.settings().current_book.auto_rotate, AutoRotate::None);
        // Quit as the app does, so the writer finishes before the test ends.
        app.update(|cx| cx.shutdown());
    }

    #[test]
    fn a_replacement_book_keeps_the_theme_file_in_the_toggle() {
        let directory = tempfile::tempdir().unwrap();
        let theme = directory.path().join("reader.json");
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../lt-ui/data/reader-themes.json"),
            &theme,
        )
        .unwrap();
        let args = super::super::arguments()
            .try_get_matches_from([
                "lt-app".as_ref(),
                "--theme-file".as_ref(),
                theme.as_os_str(),
                "book.cbz".as_ref(),
            ])
            .unwrap();
        let launch = ReaderLaunch::from_args(&args).unwrap();
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz");
        let mut app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(source.clone(), launch.clone(), cx).unwrap()
        });
        app.run_until_parked();
        let press = |app: &mut gpui_kit::TestAppContext, keys| {
            app.update_window(window.into(), |_, window, cx| {
                window.activate_window();
                window.draw(cx).clear(cx);
            })
            .unwrap();
            app.simulate_keystrokes(window.into(), keys);
            app.run_until_parked();
        };
        press(&mut app, "t");
        app.update(|cx| launch.clone().replace(source.clone(), window, cx))
            .unwrap();
        app.run_until_parked();
        app.update(|cx| {
            let reader = window.read(cx).unwrap();
            assert_eq!(reader.theme_source(), ThemeSource::System);
            assert_eq!(reader.theme_file(), Some(theme.as_path()));
        });
        press(&mut app, "t t t");
        app.update(|cx| {
            assert_eq!(
                window.read(cx).unwrap().theme_source(),
                ThemeSource::File(theme.clone())
            );
        });
    }

    #[test]
    fn the_book_picker_reuses_the_window_and_continues_the_page_mode() {
        let mut app = gpui_kit::TestAppContext::single();
        let mut launch = ReaderLaunch::default();
        launch.settings.book_policy.page_mode = SelectMode::Continue;
        app.update(|cx| launch.prompt(false, cx));
        assert!(!app.did_prompt_for_paths());

        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/kill-test/sample.cbz");
        let directory = tempfile::tempdir().unwrap();
        let books = directory.path();
        std::fs::copy(&source, books.join("sample.cbz")).unwrap();
        std::fs::copy(&source, books.join("second.cbz")).unwrap();
        let folder = books.join("folder");
        std::fs::create_dir(&folder).unwrap();
        image::RgbaImage::from_pixel(3, 3, image::Rgba([40, 80, 120, 255]))
            .save(folder.join("folder-canary.png"))
            .unwrap();
        let window = app.update(|cx| {
            launch.bind_open(cx);
            super::super::open_window(books.join("sample.cbz"), launch, cx).unwrap()
        });
        app.run_until_parked();
        app.update_window(window.into(), |_, window, cx| {
            window.activate_window();
            window.draw(cx).clear(cx);
        })
        .unwrap();
        app.simulate_keystrokes(window.into(), "s");
        let first = app.update(|cx| {
            assert_eq!(
                window.read(cx).unwrap().book_setting().page_mode,
                PageMode::WidePage
            );
            window.root(cx).unwrap().entity_id()
        });

        app.dispatch_action(window.into(), OpenBookFolder);
        assert!(app.did_prompt_for_paths());
        app.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files && !options.multiple);
            None
        });
        app.run_until_parked();
        app.update(|cx| assert_eq!(window.root(cx).unwrap().entity_id(), first));

        let mut visual = gpui_kit::VisualTestContext::from_window(window.into(), &app);
        for (path, replaced) in [("bad.txt", false), ("second.cbz", true)] {
            app.dispatch_action(window.into(), OpenBookFile);
            assert!(app.did_prompt_for_paths());
            app.simulate_path_prompt_response(|options| {
                assert!(!options.directories && options.files && !options.multiple);
                Some(vec![books.join(path)])
            });
            app.run_until_parked();
            app.update(|cx| {
                assert_eq!(window.root(cx).unwrap().entity_id() != first, replaced);
                assert_eq!(
                    window.read(cx).unwrap().book_setting().page_mode,
                    PageMode::WidePage
                );
            });
        }
        let archive_title = visual.window_title().unwrap();
        assert!(archive_title.contains("second.cbz") && archive_title.ends_with(" — page 10.png"));

        let archive_root = app.update(|cx| window.root(cx).unwrap().entity_id());
        app.dispatch_action(window.into(), OpenBookFolder);
        app.simulate_path_prompt_response(|options| {
            assert!(options.directories && !options.files && !options.multiple);
            Some(vec![folder])
        });
        app.run_until_parked();
        assert!(
            visual
                .window_title()
                .unwrap()
                .ends_with(" — folder-canary.png")
        );
        app.update(|cx| {
            assert_ne!(window.root(cx).unwrap().entity_id(), archive_root);
            assert_eq!(
                window.read(cx).unwrap().book_setting().page_mode,
                PageMode::WidePage
            );
        });
    }
}
