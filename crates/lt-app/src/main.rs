//! Leafturn's command line and application wiring.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};

use gpui_kit::{
    AppContext as _, Bounds, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use lt_core::{
    book_setting::PageSortMode,
    page_order::{PageListing, PageRequest},
};
use lt_format_api::{FormatProvider, PixelFormat};
use lt_format_host::{
    book::{Book, FolderOptions, FolderRecursion, PageOrdering, ZipOptions, is_still},
    registry::{Executor, Registration, Registry},
    still::StillPolicy,
};
use lt_provider_zip::{Encoding, NamePolicy};
use lt_raster::source::LevelSprites;
use lt_ui::reader::{LoadedPage, PageLoader, ReaderOptions, ReaderView, ThemeSource};

fn arguments() -> clap::Command {
    use clap::{Arg, ArgAction, Command, value_parser};
    Command::new("lt-app")
        .override_usage("lt-app <folder|image|file.zip|file.cbz|file.cbr> [OPTIONS]")
        .after_help("Left or Page Up: previous frame. Right or Page Down: next frame.\nHold Shift to step one page. Press S to switch between single and facing pages.\nPress O to toggle page order, 1 for Entry, or 2 for Filename.\nPress P to open or close the page list. Use arrows to browse and Enter to jump.\nPress F6 to move between the reader and an open page list.\nPress T to cycle themes, Tab to move between controls, or Ctrl+Alt+Shift+T for the safe theme.")
        .arg(
            Arg::new("path")
                .required(true)
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(
            Arg::new("recursive")
                .long("recursive")
                .action(ArgAction::SetTrue)
                .conflicts_with("no-recursive")
                .help("Include pages from subfolders"),
        )
        .arg(
            Arg::new("no-recursive")
                .long("no-recursive")
                .action(ArgAction::SetTrue)
                .help("Read only the top-level folder"),
        )
        .arg(
            Arg::new("add-extension")
                .long("add-extension")
                .value_name("EXT")
                .action(ArgAction::Append)
                .help("Include image pages with this extension; content must be recognisable"),
        )
        .arg(
            Arg::new("exclude-extension")
                .long("exclude-extension")
                .value_name("EXT")
                .action(ArgAction::Append)
                .help("Skip image pages with this extension"),
        )
        .arg(
            Arg::new("pixel-aspect")
                .long("pixel-aspect")
                .action(ArgAction::SetTrue)
                .help("Use the image's physical pixel aspect ratio"),
        )
        .arg(
            Arg::new("maximum-source-size")
                .long("maximum-source-size")
                .value_name("WIDTHxHEIGHT")
                .value_parser(parse_size)
                .help("Fit the loaded page within these dimensions"),
        )
        .arg(
            Arg::new("no-zip")
                .long("no-zip")
                .action(ArgAction::SetTrue)
                .help("Disable ZIP and CBZ books"),
        )
        .arg(
            Arg::new("zip-extension")
                .long("zip-extension")
                .value_name("EXT")
                .action(ArgAction::Append)
                .help("Recognize this ZIP extension in place of the defaults zip and cbz"),
        )
        .arg(
            Arg::new("zip-encoding")
                .long("zip-encoding")
                .value_parser(["auto", "utf8", "legacy"])
                .default_value("auto")
                .help("Choose how to decode ZIP names without the UTF-8 flag"),
        )
        .arg(
            Arg::new("zip-code-page")
                .long("zip-code-page")
                .value_name("ENCODING")
                .value_parser(parse_code_page)
                .default_value("windows-1252")
                .help("Legacy ZIP name encoding for auto and legacy, such as shift_jis"),
        )
        .arg(
            Arg::new("theme")
                .long("theme")
                .value_parser(["light", "dark"])
                .conflicts_with("theme-file")
                .help("Start with a built-in theme (default: dark)"),
        )
        .arg(
            Arg::new("theme-file")
                .long("theme-file")
                .value_name("PATH")
                .value_parser(value_parser!(PathBuf))
                .help("Use the first variant of a Kit JSON or JSON5 theme and watch for edits"),
        )
        .arg(
            Arg::new("safe-theme")
                .long("safe-theme")
                .action(ArgAction::SetTrue)
                .help("Start with the high-contrast, motion-free theme"),
        )
}

fn parse_code_page(label: &str) -> Result<&'static Encoding, String> {
    Encoding::for_label_no_replacement(label.as_bytes())
        .filter(|encoding| encoding.is_ascii_compatible())
        .ok_or_else(|| format!("unsupported ZIP code page: {label}"))
}

fn theme_source(args: &clap::ArgMatches) -> ThemeSource {
    if args.get_flag("safe-theme") {
        return ThemeSource::Safe;
    }
    if let Some(path) = args.get_one::<PathBuf>("theme-file") {
        return ThemeSource::File(path.clone());
    }
    match args.get_one::<String>("theme").map(String::as_str) {
        Some("light") => ThemeSource::Light,
        _ => ThemeSource::Dark,
    }
}

fn parse_size(text: &str) -> Result<(std::num::NonZeroU32, std::num::NonZeroU32), String> {
    let invalid = || "expected positive WIDTHxHEIGHT".to_owned();
    let (w, h) = text.split_once('x').ok_or_else(invalid)?;
    Ok((
        w.parse().map_err(|_| invalid())?,
        h.parse().map_err(|_| invalid())?,
    ))
}

fn reader_policy(args: &clap::ArgMatches) -> StillPolicy {
    let mut policy = StillPolicy::default();
    for ext in args
        .get_many::<String>("add-extension")
        .into_iter()
        .flatten()
    {
        policy.add_extension(ext);
    }
    for ext in args
        .get_many::<String>("exclude-extension")
        .into_iter()
        .flatten()
    {
        policy.exclude_extension(ext);
    }
    policy.use_pixel_aspect = args.get_flag("pixel-aspect");
    policy.maximum_source_size = args.get_one("maximum-source-size").copied();
    policy
}

fn folder_recursion(args: &clap::ArgMatches) -> FolderRecursion {
    if args.get_flag("recursive") {
        FolderRecursion::On
    } else if args.get_flag("no-recursive") {
        FolderRecursion::Off
    } else {
        FolderRecursion::Unremembered
    }
}

#[derive(Default)]
struct OpenOptions {
    recursion: FolderRecursion,
    zip: ZipOptions,
}

impl OpenOptions {
    fn from_args(args: &clap::ArgMatches) -> Self {
        let fallback = *args
            .get_one::<&'static Encoding>("zip-code-page")
            .expect("ZIP code page has a default");
        let names = match args.get_one::<String>("zip-encoding").map(String::as_str) {
            Some("utf8") => NamePolicy::Utf8,
            Some("legacy") => NamePolicy::Legacy(fallback),
            _ => NamePolicy::Auto { fallback },
        };
        let mut zip = ZipOptions {
            enabled: !args.get_flag("no-zip"),
            names,
            ..ZipOptions::default()
        };
        if let Some(extensions) = args.get_many::<String>("zip-extension") {
            zip.extensions = extensions.cloned().collect();
        }
        Self {
            recursion: folder_recursion(args),
            zip,
        }
    }
}

fn main() -> ExitCode {
    let args = arguments().get_matches();
    let path = args.get_one::<PathBuf>("path").expect("required book path");
    let stills = stills(reader_policy(&args));
    let options = OpenOptions::from_args(&args);
    if !path.is_dir()
        && !options.zip.matches(path)
        && !extension_is(path, "cbr")
        && !is_still(&stills, path)
    {
        eprintln!(
            "Expected a folder, supported still image, ZIP, CBZ or CBR archive.\n{}",
            arguments().render_usage()
        );
        return ExitCode::from(2);
    }
    run(path.clone(), options, stills, theme_source(&args))
}

fn extension_is(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

fn run(path: PathBuf, options: OpenOptions, stills: Registry, theme: ThemeSource) -> ExitCode {
    let failed = Arc::new(AtomicBool::new(false));
    let window_failed = Arc::clone(&failed);
    gpui_kit::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            if let Err(error) = open_window(path, options, stills, theme, cx) {
                eprintln!("Could not open the reader window: {error}");
                window_failed.store(true, Ordering::Relaxed);
                cx.quit();
            }
        });
    if failed.load(Ordering::Relaxed) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn open_window(
    path: PathBuf,
    book_options: OpenOptions,
    stills: Registry,
    theme: ThemeSource,
    cx: &mut gpui_kit::App,
) -> gpui_kit::Result<gpui_kit::WindowHandle<ReaderView>> {
    gpui_kit::init(cx);
    let book_name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    let title = format!("Leafturn — {}", book_name.replace(char::is_control, "�"));
    let bounds = Bounds::centered(None, size(px(900.0), px(720.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(570.0), px(240.0))),
        titlebar: Some(TitlebarOptions {
            title: Some(title.clone().into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    cx.open_window(options, |window, cx| {
        cx.new(|cx| {
            let mut reader = ReaderView::with_loader(
                title,
                ReaderOptions::default(),
                move || {
                    let book = open(&path, &book_options, stills)?;
                    let count = NonZeroUsize::new(book.count())
                        .ok_or("This folder has no supported image pages")?;
                    Ok((count, ReaderBook(book)))
                },
                window,
                cx,
            );
            reader.select_theme(theme, window, cx);
            reader
        })
    })
}

fn open(path: &Path, options: &OpenOptions, stills: Registry) -> Result<Book, String> {
    if path.is_dir() {
        return Book::open_folder(
            path,
            stills,
            &FolderOptions {
                recursion: options.recursion,
                ..FolderOptions::default()
            },
        )
        .map_err(|error| format!("Could not open folder — {error}"));
    }
    if options.zip.matches(path) {
        return Book::open_zip(path, stills, &options.zip)
            .map_err(|error| format!("Could not open book — {error}"));
    }
    let mut archives = Registry::default();
    if extension_is(path, "cbr") {
        register(&mut archives, rar_worker()?, Executor::Worker);
    }
    Book::open(path, &mut archives, stills)
        .map_err(|error| format!("Could not open book — {error}"))
}

struct ReaderBook(Book);

impl PageLoader for ReaderBook {
    fn listing(&self) -> Option<Arc<dyn PageListing>> {
        Some(Arc::new(self.0.listing()))
    }

    fn decode(&mut self, index: usize) -> Result<LoadedPage, String> {
        let request = self
            .0
            .order()
            .request(index)
            .expect("reader cursor is in its order");
        load_page(&mut self.0, request)
    }

    fn sort(&mut self, mode: PageSortMode, anchor: usize) -> Option<usize> {
        let book = &mut self.0;
        if !book.select(anchor) {
            return None;
        }
        book.sort(if mode == PageSortMode::FileName {
            PageOrdering::FileName
        } else {
            PageOrdering::Entry
        });
        book.order().ordinal(book.active()?)
    }

    fn finish_listing(&mut self) -> Result<Option<(NonZeroUsize, usize)>, String> {
        let book = &mut self.0;
        book.select(0);
        if !book.finish_listing().map_err(|error| error.to_string())? {
            return Ok(None);
        }
        let count = NonZeroUsize::new(book.count()).expect("a completed book has pages");
        let index = book
            .active()
            .and_then(|first| book.order().ordinal(first))
            .unwrap_or(0);
        Ok(Some((count, index)))
    }
}

fn stills(policy: StillPolicy) -> Registry {
    let mut stills = Registry::default();
    stills.still_policy = policy;
    register(
        &mut stills,
        Box::new(lt_png::PngProvider::default()),
        Executor::Builtin,
    );
    register(
        &mut stills,
        Box::new(lt_image::ImageProvider::default()),
        Executor::Builtin,
    );
    stills
}

fn load_page(book: &mut Book, request: PageRequest) -> Result<LoadedPage, String> {
    let page = book
        .decode_request(request)
        .map_err(|error| error.to_string())?;
    let frame = page.frame;
    if frame.shape.format != PixelFormat::Rgba8 {
        return Err("Unsupported pixel format".into());
    }
    let sprites = LevelSprites::from_rgba(
        frame.shape.width,
        frame.shape.height,
        frame.pixels,
        page.orientation,
    );
    let name = book
        .label(request.handle())
        .expect("decoded page is in the book")
        .into_owned();
    Ok(LoadedPage {
        name,
        pixel_aspect: page.pixel_aspect,
        sprites: Arc::new(sprites),
    })
}

fn register(registry: &mut Registry, provider: Box<dyn FormatProvider>, executor: Executor) {
    registry
        .register(Registration {
            provider,
            executor,
            priority: 0,
        })
        .expect("built-in providers have unique IDs");
}

#[cfg(target_os = "linux")]
fn rar_worker() -> Result<Box<dyn FormatProvider>, String> {
    use lt_format_host::{
        book::MEMBER_BYTES,
        worker::{WorkerProvider, WorkerSpec},
    };

    let program = rar_program(
        std::env::var_os("LEAFTURN_RAR_WORKER"),
        std::env::current_exe(),
    )?;
    let mut spec = WorkerSpec::new(program.clone());
    spec.arena_bytes = u64::from(MEMBER_BYTES);
    let worker = WorkerProvider::start(spec).map_err(|error| {
        format!(
            "Could not start archive pack at {} — {error}",
            program.display()
        )
    })?;
    Ok(Box::new(worker))
}

#[cfg(target_os = "linux")]
fn rar_program(
    configured: Option<std::ffi::OsString>,
    current_exe: std::io::Result<PathBuf>,
) -> Result<PathBuf, String> {
    let program = match configured {
        Some(path) => PathBuf::from(path),
        None => current_exe
            .map_err(|error| error.to_string())?
            .with_file_name("lt-archive-worker"),
    };
    if !program.is_file() {
        return Err(format!(
            "CBR needs the archive pack at {}. Set LEAFTURN_RAR_WORKER to its path.",
            program.display()
        ));
    }
    std::fs::canonicalize(program).map_err(|error| error.to_string())
}

#[cfg(not(target_os = "linux"))]
fn rar_worker() -> Result<Box<dyn FormatProvider>, String> {
    Err("The CBR archive worker currently supports Linux".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/kill-test")
            .join(name)
    }

    #[test]
    fn the_app_wires_cbz_members_to_display_sprites() {
        let mut book = open(
            &fixture("sample.cbz"),
            &OpenOptions::default(),
            stills(StillPolicy::default()),
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(book.count(), 3);
        let request = book.order().request(0).unwrap();
        let first = load_page(&mut book, request).unwrap();
        assert_eq!(first.name, "page 10.png");
        assert_eq!(first.sprites.pyramid().height(), 560);
        assert!(book.decode(3).is_err());
        assert!(
            open(
                &fixture("absent.cbz"),
                &OpenOptions::default(),
                stills(StillPolicy::default())
            )
            .is_err()
        );
        assert!(extension_is(Path::new("Comic.CBZ"), "cbz"));
    }

    #[test]
    fn reader_sort_preserves_the_selected_archive_duplicate() {
        let mut reader = ReaderBook(
            open(
                &fixture("sample.cbz"),
                &OpenOptions::default(),
                stills(StillPolicy::default()),
            )
            .unwrap(),
        );
        assert_eq!(reader.sort(PageSortMode::Entry, 3), None);
        let selected = reader.0.order().request(2).unwrap().handle();
        let locator = reader.0.locator(selected).unwrap();
        let index = reader.sort(PageSortMode::FileName, 2).unwrap();
        assert_eq!(index, 1);
        let sorted = reader.0.order().request(index).unwrap();
        assert_eq!(sorted.handle(), selected);
        assert_eq!(reader.0.locator(selected), Some(locator));
        assert_eq!(
            reader.0.decode_request(sorted).unwrap().frame.pixels[..4],
            [0xed, 0xdc, 0xcf, 0xff]
        );
        assert_eq!(reader.sort(PageSortMode::Entry, index), Some(2));
    }

    #[test]
    fn zip_options_choose_the_archive_extensions_and_name_policy() {
        let directory = tempfile::tempdir().unwrap();
        let zip = directory.path().join("comic.ZIP");
        let custom = directory.path().join("comic.BOOK");
        for path in [&zip, &custom] {
            std::fs::copy(fixture("sample.cbz"), path).unwrap();
        }
        let open_with = |path: &Path, options: &OpenOptions| {
            open(path, options, stills(StillPolicy::default()))
        };
        let defaults = OpenOptions::default();
        assert!(matches!(defaults.zip.names, NamePolicy::Auto { .. }));
        assert_eq!(open_with(&zip, &defaults).unwrap().count(), 3);
        assert!(open_with(&custom, &defaults).is_err());
        for mode in ["auto", "utf8", "legacy"] {
            let args = arguments()
                .try_get_matches_from([
                    "lt-app",
                    "comic.BOOK",
                    "--zip-extension",
                    ".book",
                    "--zip-encoding",
                    mode,
                    "--zip-code-page",
                    "shift_jis",
                ])
                .unwrap();
            let options = OpenOptions::from_args(&args);
            let sjis = Encoding::for_label(b"shift_jis").unwrap();
            assert_eq!(
                options.zip.names,
                match mode {
                    "auto" => NamePolicy::Auto { fallback: sjis },
                    "utf8" => NamePolicy::Utf8,
                    _ => NamePolicy::Legacy(sjis),
                }
            );
            assert_eq!(open_with(&custom, &options).unwrap().count(), 3);
            assert!(open_with(&zip, &options).is_err());
        }
        let disabled = arguments()
            .try_get_matches_from(["lt-app", "--no-zip", "comic.ZIP"])
            .unwrap();
        assert!(open_with(&zip, &OpenOptions::from_args(&disabled)).is_err());
    }

    #[test]
    fn the_application_opens_a_reader_window_on_the_test_platform() {
        let mut app = gpui_kit::TestApp::new();
        let window = app
            .update(|cx| {
                open_window(
                    fixture("sample.cbz"),
                    OpenOptions::default(),
                    stills(StillPolicy::default()),
                    ThemeSource::Dark,
                    cx,
                )
            })
            .unwrap();
        app.update(|cx| window.read_with(cx, |_, _| ()).unwrap());
    }

    #[test]
    fn theme_arguments_select_a_builtin_or_file_and_allow_safe_startup() {
        for (options, expected) in [
            (&[][..], ThemeSource::Dark),
            (&["--theme", "light"][..], ThemeSource::Light),
            (&["--theme", "dark"][..], ThemeSource::Dark),
            (
                &["--theme-file", "reader.json5"][..],
                ThemeSource::File("reader.json5".into()),
            ),
            (
                &["--safe-theme", "--theme-file", "reader.json5"][..],
                ThemeSource::Safe,
            ),
        ] {
            let args = arguments()
                .try_get_matches_from(
                    ["lt-app", "book.cbz"]
                        .into_iter()
                        .chain(options.iter().copied()),
                )
                .unwrap();
            assert_eq!(theme_source(&args), expected);
        }
    }

    #[test]
    fn the_app_opens_a_folder_or_an_image_through_the_same_loader() {
        let temporary = tempfile::tempdir().unwrap();
        let nested = temporary.path().join("chapter");
        std::fs::create_dir(&nested).unwrap();
        let path = nested.join("page.png");
        std::fs::write(
            &path,
            include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png"),
        )
        .unwrap();

        let flat_args = arguments()
            .try_get_matches_from(["lt-app", "book", "--no-recursive"])
            .unwrap();
        let flat = open(
            temporary.path(),
            &OpenOptions::from_args(&flat_args),
            stills(reader_policy(&flat_args)),
        )
        .unwrap();
        assert_eq!(flat.count(), 0);
        for path in [temporary.path(), path.as_path()] {
            let mut book = open(
                path,
                &OpenOptions::default(),
                stills(StillPolicy::default()),
            )
            .unwrap();
            assert_eq!(book.count(), 1);
            let request = book.order().request(0).unwrap();
            assert_eq!(load_page(&mut book, request).unwrap().name, "page.png");
        }
    }

    #[test]
    fn recursion_and_still_policy_work_together_for_folder_and_loose_pages() {
        let temporary = tempfile::tempdir().unwrap();
        let nested = temporary.path().join("chapter");
        std::fs::create_dir(&nested).unwrap();
        let png = include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png");
        std::fs::write(temporary.path().join("skipped.png"), png).unwrap();
        let loose = nested.join("page.scan");
        std::fs::write(&loose, png).unwrap();
        let args = arguments()
            .try_get_matches_from([
                "lt-app",
                "--recursive",
                "book",
                "--add-extension",
                "scan",
                "--exclude-extension",
                "png",
                "--maximum-source-size",
                "16x16",
            ])
            .unwrap();
        for path in [temporary.path(), loose.as_path()] {
            let mut book = open(
                path,
                &OpenOptions::from_args(&args),
                stills(reader_policy(&args)),
            )
            .unwrap();
            assert_eq!(book.count(), 1);
            let request = book.order().request(0).unwrap();
            let page = load_page(&mut book, request).unwrap();
            let size = page.sprites.pyramid();
            assert_eq!(page.name, "page.scan");
            assert_eq!(size.width().max(size.height()), 16);
        }
    }

    #[test]
    fn cli_policy_changes_the_opened_pages_and_their_geometry() {
        let args = arguments()
            .try_get_matches_from([
                "lt-app",
                "book.cbz",
                "--add-extension",
                "scan",
                "--add-extension",
                "cbz",
                "--exclude-extension",
                "png",
                "--maximum-source-size",
                "16x3",
                "--pixel-aspect",
            ])
            .unwrap();
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/baseline-stills/pages.cbz");
        let mut book = open(
            &path,
            &OpenOptions::from_args(&args),
            stills(reader_policy(&args)),
        )
        .unwrap();
        let custom = (0..book.count())
            .find(|&i| book.name(i).as_deref() == Some("custom.scan"))
            .unwrap();
        let request = book.order().request(custom).unwrap();
        let page = load_page(&mut book, request).unwrap();
        assert_eq!(
            (
                page.sprites.pyramid().width(),
                page.sprites.pyramid().height()
            ),
            (6, 3)
        );
        assert!((page.pixel_aspect - 2.0).abs() < 0.001);
        assert!(!(0..book.count()).any(|i| book.name(i).as_deref() == Some("wide.png")));
        for invalid in ["2", "0x4", "4x0"] {
            assert!(parse_size(invalid).is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_archive_pack_path_can_be_overridden_and_must_exist() {
        let path = std::env::current_exe().unwrap();
        let result = rar_program(Some(path.clone().into_os_string()), Ok(PathBuf::new()));
        assert_eq!(result, Ok(path.canonicalize().unwrap()));
        assert!(
            rar_program(None, Ok(fixture("lt-app")))
                .unwrap_err()
                .contains("lt-archive-worker")
        );
        assert!(rar_program(None, Err(std::io::Error::other("no executable path"))).is_err());
    }
}
