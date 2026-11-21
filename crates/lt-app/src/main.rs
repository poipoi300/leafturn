//! Leafturn's command line and application wiring.

use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};

use gpui_kit::{
    AppContext as _, Bounds, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use lt_format_api::{FormatProvider, PixelFormat};
use lt_format_host::still::StillPolicy;
use lt_format_host::{
    book::Book,
    registry::{Executor, Registration, Registry},
};
use lt_raster::source::LevelSprites;
use lt_ui::reader::{LoadedPage, ReaderView};

fn arguments() -> clap::Command {
    use clap::{Arg, ArgAction, Command, value_parser};
    Command::new("lt-app")
        .override_usage("lt-app <file.cbz|file.cbr> [OPTIONS]")
        .after_help("Left or Page Up: previous frame. Right or Page Down: next frame.\nHold Shift to step one page. Press S to switch between single and facing pages.")
        .arg(
            Arg::new("archive")
                .required(true)
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(
            Arg::new("add-extension")
                .long("add-extension")
                .value_name("EXT")
                .action(ArgAction::Append)
                .help("Include archive pages with this extension; content must be recognisable"),
        )
        .arg(
            Arg::new("exclude-extension")
                .long("exclude-extension")
                .value_name("EXT")
                .action(ArgAction::Append)
                .help("Skip archive pages with this extension"),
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

fn main() -> ExitCode {
    let args = arguments().get_matches();
    let path = args
        .get_one::<PathBuf>("archive")
        .expect("required archive");
    if !extension_is(path, "cbz") && !extension_is(path, "cbr") {
        eprintln!(
            "Expected a .cbz or .cbr archive.\n{}",
            arguments().render_usage()
        );
        return ExitCode::from(2);
    }
    run(path.clone(), reader_policy(&args))
}

fn extension_is(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

fn run(path: PathBuf, policy: StillPolicy) -> ExitCode {
    let failed = Arc::new(AtomicBool::new(false));
    let window_failed = Arc::clone(&failed);
    gpui_kit::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            if let Err(error) = open_window(path, policy, cx) {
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
    policy: StillPolicy,
    cx: &mut gpui_kit::App,
) -> gpui_kit::Result<gpui_kit::WindowHandle<ReaderView>> {
    let title = format!(
        "Leafturn — {}",
        path.file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
    );
    let bounds = Bounds::centered(None, size(px(900.0), px(720.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some(title.clone().into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    cx.open_window(options, |window, cx| {
        cx.new(|cx| {
            ReaderView::new(
                title,
                move || {
                    let mut book = open(&path, policy)?;
                    Ok((book.count(), move |index| load_page(&mut book, index)))
                },
                window,
                cx,
            )
        })
    })
}

fn open(path: &Path, policy: StillPolicy) -> Result<Book, String> {
    let mut archives = Registry::default();
    if extension_is(path, "cbr") {
        register(&mut archives, rar_worker()?, Executor::Worker);
    } else {
        let fallback =
            lt_provider_zip::Encoding::for_label(b"windows-1252").expect("a supported code page");
        register(
            &mut archives,
            Box::new(lt_provider_zip::ZipProvider::new(
                lt_provider_zip::NamePolicy::Auto { fallback },
            )),
            Executor::Builtin,
        );
    }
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
    Book::open(path, &mut archives, stills)
        .map_err(|error| format!("Could not open archive — {error}"))
}

fn load_page(book: &mut Book, index: usize) -> Result<LoadedPage, String> {
    let page = book.decode(index).map_err(|error| error.to_string())?;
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
        .name(index)
        .expect("decoded page is in the book")
        .to_owned();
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
        let mut book = open(&fixture("sample.cbz"), StillPolicy::default())
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(book.count().get(), 3);
        let first = load_page(&mut book, 0).unwrap();
        assert_eq!(first.name, "page 10.png");
        assert_eq!(first.sprites.pyramid().height(), 560);
        assert!(load_page(&mut book, 3).is_err());
        assert!(open(&fixture("absent.cbz"), StillPolicy::default()).is_err());
        assert!(extension_is(Path::new("Comic.CBZ"), "cbz"));
    }

    #[test]
    fn the_application_opens_a_reader_window_on_the_test_platform() {
        let mut app = gpui_kit::TestApp::new();
        let window = app
            .update(|cx| open_window(fixture("sample.cbz"), StillPolicy::default(), cx))
            .unwrap();
        app.update(|cx| window.read_with(cx, |_, _| ()).unwrap());
    }

    #[test]
    fn cli_policy_changes_the_opened_pages_and_their_geometry() {
        let args = arguments()
            .try_get_matches_from([
                "lt-app",
                "book.cbz",
                "--add-extension",
                "scan",
                "--exclude-extension",
                "png",
                "--maximum-source-size",
                "16x3",
                "--pixel-aspect",
            ])
            .unwrap();
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/baseline-stills/pages.cbz");
        let mut book = open(&path, reader_policy(&args)).unwrap();
        let custom = (0..book.count().get())
            .find(|&i| book.name(i) == Some("custom.scan"))
            .unwrap();
        let page = load_page(&mut book, custom).unwrap();
        assert_eq!(
            (
                page.sprites.pyramid().width(),
                page.sprites.pyramid().height()
            ),
            (6, 3)
        );
        assert!((page.pixel_aspect - 2.0).abs() < 0.001);
        assert!(!(0..book.count().get()).any(|i| book.name(i) == Some("wide.png")));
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
