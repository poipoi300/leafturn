//! Leafturn's command line and application wiring.

use std::ffi::OsString;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    hash::{DefaultHasher, Hash as _, Hasher as _},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};

use gpui_kit::{
    AppContext as _, Bounds, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use lt_core::atlas_budget::AtlasLimits;
#[cfg(test)]
use lt_core::page_order::PageRequest;
use lt_core::pyramid::{Pyramid, TileGrid};
use lt_core::{
    book_setting::{BookSetting, PageSortMode},
    page_order::PageListing,
};
use lt_format_api::{FormatProvider, PixelFormat};
use lt_format_host::{
    book::{
        Book, BookError, CodecInputBudget, DecodeBudget, DecodeQuality, FolderOptions,
        FolderRecursion, LOCAL_STILL_BYTES, MEMBER_BYTES, PREVIEW_FRAME_BYTES, PageDecode,
        PageOrdering, ZipOptions, frame_limit,
    },
    registry::{Executor, Registration, Registry},
    still::StillPolicy,
};
use lt_platform::{
    ActivationQueue, OpenRequest, OpenSource,
    instance::{Claim, Handoff, InstanceError, Primary, ProfileLock, claim, claim_alone},
    notice::{self, Urgency},
    profile::{Environment, Profile, ProfileMode},
};
use lt_provider_zip::{Encoding, NamePolicy};
use lt_raster::{
    color::{ColorMetadata, ColorPipeline},
    source::{RegionSprites, TileRead},
};
use lt_sched::still::{Bytes, Device, Group, Limits, Work};
use lt_ui::import_wizard::{ImportWizardEvent, ImportWizardView};
use lt_ui::pacing::{WindowRole, inactive_frame_interval};
use lt_ui::reader::{
    ArchiveProgress, DecodeCredit, DecodeFailure, DecodeJob, DecodeKey, DecodeOutput,
    DecodeUrgency, DetailHint, LoadedPage, MOUNT_BLOCKED_NOTICE, NarrowedDetail, Quality,
    ReaderOptions, ReaderView, ScheduledBook, SettledListing, Shown, StartPage, ThemeSource,
    probe::{ReaderProbe, ReaderProbeConfig},
};

const MIB: u64 = 1 << 20;
/// Peak bytes of a 1024-square preview: at most 8 MiB of `Rgba16`, which
/// narrows in place to a 4 MiB plane, or two 4 MiB planes while rotating.
/// Its completed pyramid and coarse tile are smaller.
const PREVIEW_OUTPUT: u64 = PREVIEW_FRAME_BYTES;
const STAGING_BYTES: u64 = 2 * MIB;
/// Decode slots a still page's job takes.
const DECODE_CPU: usize = 1;

mod adjacent;
mod archive;
mod book_open;
mod bookmark;
mod import;
mod library_cli;
mod pdf;
mod playlist;
#[cfg(test)]
mod plugin_cost_tests;
mod plugins;
#[cfg(test)]
mod reader_benchmark_tests;
mod reader_window;
mod remember;
mod routing;
mod scene;
#[cfg(target_os = "linux")]
mod scripts;
mod session;
mod shell_launch;
#[cfg(target_os = "linux")]
mod svg;
mod thumbnails;
use book_open::{Opening, ReaderLaunch};
use plugins::StillProviders;
use shell_launch::Start;

fn arguments() -> clap::Command {
    use clap::{Arg, ArgAction, Command, value_parser};
    Command::new("lt-app")
        .override_usage("lt-app [OPTIONS] [--] <folder|image|file.zip|file.cbz|file.rar|file.cbr|file.7z|file.cb7|file.tar|file.cbt|file.lha|file.lzh|file.pdf>...")
        .after_help("Left or Page Up: previous frame. Right or Page Down: next frame.\nHold Shift to step one page. Press S to switch between single and facing pages.\nPress O to toggle page order, 1 for Entry, or 2 for Filename.\nPress P to open or close the page list. Use arrows to browse and Enter to jump.\nPress F6 to move between the reader and an open page list.\n[ and ] rotate, Shift+[ and Shift+] turn 90°, V flips vertically, = and - zoom, Shift+R resets the view, and N toggles nearest-neighbour sampling.\nCtrl+O opens a file, Ctrl+Shift+O opens a folder and Ctrl+, opens the searchable settings (use Cmd on macOS).\nPress T to cycle themes, Tab to move between controls, or Ctrl+Alt+Shift+T for the safe theme.")
        .arg(
            Arg::new("path")
                .num_args(1..)
                .value_parser(value_parser!(OsString))
                .help("Books to open. Put -- before one whose name starts with -")
                .long_help(
                    "Books to open: folders, images, ZIP, CBZ, RAR, CBR, 7z, CB7, TAR, CBT, LHA, LZH or PDF files, or file:// URIs. \
                     The first opens in the running program's selected window, or in a new one \
                     with --new-window, and each other opens in a window of its own. Put -- \
                     before a name that starts with -.",
                ),
        )
        .arg(
            Arg::new("new-window")
                .short('n')
                .long("new-window")
                .value_name("on|off")
                .num_args(0..=1)
                .require_equals(true)
                .default_missing_value("on")
                .value_parser(["on", "off"])
                .help("Open every book in a new window, which is what a bare --new-window and =on do; =off uses the selected window"),
        )
        .arg(plugins::plugin_dir_arg())
        .arg(
            Arg::new("portable")
                .long("portable")
                .action(ArgAction::SetTrue)
                .help("Keep settings and the library beside the program, and share them only with other portable launches"),
        )
        .arg(
            Arg::new("blank")
                .short('b')
                .long("blank")
                .action(ArgAction::SetTrue)
                .help("Start with an empty window when no book is given"),
        )
        .arg(
            Arg::new("import-wizard")
                .long("import-wizard")
                .action(ArgAction::SetTrue)
                .conflicts_with_all(["probe", "settings", "library"])
                .help("Open the NeeView import wizard for this profile"),
        )
        .arg(
            Arg::new("settings")
                .long("settings")
                .value_name("PATH")
                .value_parser(value_parser!(PathBuf))
                .help("Read book, view and appearance settings from a native settings.toml and save edits to it"),
        )
        .arg(
            Arg::new("library")
                .long("library")
                .value_name("PATH")
                .value_parser(value_parser!(PathBuf))
                .help("Remember where each book was left in this library database, and return there when it reopens"),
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
            Arg::new("low-memory")
                .long("low-memory")
                .action(ArgAction::SetTrue)
                .help("Use the 192 MiB host media profile"),
        )
        .arg(
            Arg::new("decode-workers")
                .long("decode-workers")
                .value_parser(value_parser!(u8).range(1..=4))
                .help("Concurrent still-image CPU slots (default: 4)"),
        )
        .arg(
            Arg::new("decode-cache-mib")
                .long("decode-cache-mib")
                .value_parser(value_parser!(u32).range(32..))
                .help("Shared decoded image cache cap in MiB"),
        )
        .arg(
            Arg::new("prefetch-mib")
                .long("prefetch-mib")
                .value_parser(value_parser!(u32))
                .help("Still-image prefetch allowance in MiB (0 disables prefetch)"),
        )
        .arg(
            Arg::new("hide-page-loading")
                .long("hide-page-loading")
                .action(ArgAction::SetTrue)
                .help("Hide the page loading indicator"),
        )
        .arg(
            Arg::new("probe")
                .long("probe")
                .value_name("SCENARIO[:SECONDS[:trace]]")
                .hide(true)
                .value_parser(|text: &str| ReaderProbeConfig::parse(text))
                .requires("probe-out")
                .help("Drive the reader with open, pan or churn and record JSON lines"),
        )
        .arg(
            Arg::new("probe-out")
                .long("probe-out")
                .value_name("PATH")
                .hide(true)
                .value_parser(value_parser!(PathBuf))
                .help("Where the probe writes its records"),
        )
        .arg(
            Arg::new("probe-windows")
                .long("probe-windows")
                .hide(true)
                .default_value("1")
                .value_parser(value_parser!(u8).range(1..=4))
                .help("Reader windows the probe opens on the same book"),
        )
        .arg(
            Arg::new("theme")
                .long("theme")
                .value_parser(["system", "light", "dark"])
                .conflicts_with("theme-file")
                .help("Start with a built-in theme or the OS appearance (default: the saved Theme.ThemeType, dark)"),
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
        .subcommand(import::command())
        .subcommand(library_cli::command())
        .subcommand(plugins::command())
}

fn parse_code_page(label: &str) -> Result<&'static Encoding, String> {
    Encoding::for_label_no_replacement(label.as_bytes())
        .filter(|encoding| encoding.is_ascii_compatible())
        .ok_or_else(|| format!("unsupported ZIP code page: {label}"))
}

/// The theme the command line asks for, which overrides the saved one.
fn theme_source(args: &clap::ArgMatches) -> Option<ThemeSource> {
    if args.get_flag("safe-theme") {
        return Some(ThemeSource::Safe);
    }
    if let Some(path) = args.get_one::<PathBuf>("theme-file") {
        return Some(ThemeSource::File(path.clone()));
    }
    match args.get_one::<String>("theme").map(String::as_str)? {
        "system" => Some(ThemeSource::System),
        "light" => Some(ThemeSource::Light),
        _ => Some(ThemeSource::Dark),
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

#[derive(Clone, Default)]
struct OpenOptions {
    recursion: FolderRecursion,
    zip: ZipOptions,
    decode: Limits,
    reader: ReaderOptions,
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
        let mut decode = if args.get_flag("low-memory") {
            Limits::low_memory()
        } else {
            Limits::default()
        };
        if let Some(workers) = args.get_one::<u8>("decode-workers") {
            decode.workers = usize::from(*workers);
        }
        if let Some(cache) = args.get_one::<u32>("decode-cache-mib") {
            decode.bytes -= decode.decoded;
            decode.decoded = u64::from(*cache) * MIB;
            decode.bytes += decode.decoded;
        }
        if let Some(prefetch) = args.get_one::<u32>("prefetch-mib") {
            decode.prefetch = u64::from(*prefetch) * MIB;
        }
        decode.prefetch = decode.prefetch.min(decode.bytes);
        let atlas = if args.get_flag("low-memory") {
            AtlasLimits::LOW_MEMORY
        } else {
            AtlasLimits::DEFAULT
        };
        Self {
            recursion: folder_recursion(args),
            zip,
            decode,
            reader: ReaderOptions {
                show_loading: !args.get_flag("hide-page-loading"),
                atlas,
                ..ReaderOptions::default()
            },
        }
    }
}

/// The books the command line names, as a request. Relative names resolve
/// against `base`, the directory the launch ran in.
fn command_line_request(args: &clap::ArgMatches, base: &Path) -> OpenRequest {
    let queue = ActivationQueue::from_os_strings(
        args.get_many::<OsString>("path").into_iter().flatten(),
        base,
    );
    let new_window = args
        .get_one::<String>("new-window")
        .is_some_and(|value| value == "on");
    OpenRequest::new(OpenSource::CommandLine, queue, new_window)
}

/// Selects the profile for launches that use its settings, keymap or library.
/// A native profile that cannot be found is reported and the launch goes on
/// with the files its command line names; `--portable` has no such fallback.
fn selected_profile(args: &clap::ArgMatches) -> Result<Option<Profile>, ExitCode> {
    selected_profile_in(args, &Environment::from_process())
}

fn selected_profile_in(
    args: &clap::ArgMatches,
    environment: &Environment,
) -> Result<Option<Profile>, ExitCode> {
    let portable = args.get_flag("portable");
    let mode = if portable {
        ProfileMode::Portable
    } else {
        ProfileMode::Native
    };
    match Profile::resolve(mode, environment) {
        Ok(profile) => Ok(import::uses_profile_files(args, &profile).then_some(profile)),
        Err(error) if portable => {
            notice::show(Urgency::Failure, &error.to_string());
            Err(ExitCode::from(2))
        }
        Err(error) => {
            eprintln!(
                "{error}. Settings and reading position come only from --settings and --library."
            );
            Ok(None)
        }
    }
}

/// Why a launch cannot start, printed with the usage, or `None` if it can.
fn launch_refusal(
    request: &OpenRequest,
    launch: &ReaderLaunch,
    blank: bool,
    probing: bool,
) -> Option<String> {
    let mut reasons: Vec<String> = request
        .rejected()
        .iter()
        .map(|(text, error)| routing::refusal(text, error))
        .collect();
    for path in request.paths() {
        if !launch.supports(path) {
            reasons.push(format!(
                "Expected a folder, supported still image, supported archive, or PDF: {}",
                path.display()
            ));
        }
    }
    if request.paths().is_empty() && request.rejected().is_empty() && !blank {
        reasons.push("Expected a book to open, or --blank for an empty window.".to_owned());
    }
    if probing && request.paths().len() != 1 {
        reasons.push("--probe needs exactly one book.".to_owned());
    }
    (!reasons.is_empty()).then(|| reasons.join("\n"))
}

/// What a launch holds once it knows which program runs its profile. At
/// most one field is set: a running program already holds the profile.
#[derive(Debug, Default)]
struct Session {
    /// This launch is the running program: it receives later launches'
    /// requests, and holds the profile while it does.
    primary: Option<Primary>,
    /// The profile, held by a launch that runs without the hand-off.
    profile: Option<ProfileLock>,
}

/// Becomes the running program for the profile, or hands the request to the
/// one that is. `Err` carries the exit code of a launch with nothing to
/// start: success when the running program has the request, failure when
/// the profile cannot be taken or its program does not answer, which names
/// the books that did not open. A hand-off that could not be set up is
/// reported, and the launch runs alone; when the reason names a fix, the
/// user is told it too. `shell` holds the URIs of the books a shell sent
/// in open events, which go with the command line's.
fn start_session(
    args: &clap::ArgMatches,
    request: &OpenRequest,
    blank: bool,
    base: &Path,
    probing: bool,
    target: Option<&lt_settings::neeview::apply::ProfileTarget>,
    shell: &[String],
) -> Result<Session, ExitCode> {
    // Without a profile there is nowhere to publish an address, so the launch
    // runs alone.
    let Some(target) = target else {
        return Ok(Session::default());
    };
    // `warning` says why the launch runs alone. If it cannot, both
    // reasons go in one message.
    let alone = |warning: Option<String>| match import::session_lock(target) {
        Ok(profile) => {
            if let Some(warning) = warning {
                notice::show(Urgency::Recovery, &warning);
            }
            Ok(Session {
                primary: None,
                profile: Some(profile),
            })
        }
        Err(error) => {
            let text =
                warning.map_or_else(|| error.clone(), |warning| format!("{warning}\n\n{error}"));
            notice::show(Urgency::Failure, &text);
            Err(ExitCode::FAILURE)
        }
    };
    if probing {
        return alone(None);
    }
    let directory = &target.config_dir;
    let claimed = if never_hands_off(args) {
        claim_alone(directory).map(Claim::Primary)
    } else {
        let handoff = Handoff {
            directory: base.to_path_buf(),
            arguments: args
                .get_many::<OsString>("path")
                .into_iter()
                .flatten()
                .cloned()
                .chain(shell.iter().map(OsString::from))
                .collect(),
            // `--blank` with no book asks the running program for an empty
            // window.
            new_window: request.new_window() || (blank && request.is_empty()),
        };
        claim(directory, &handoff)
    };
    match claimed {
        Ok(Claim::Delivered) => Err(ExitCode::SUCCESS),
        Ok(Claim::Primary(primary)) => Ok(Session {
            primary: Some(primary),
            profile: None,
        }),
        // The profile belongs to another session, so the launch cannot run
        // alone either.
        Err(error @ (InstanceError::Profile(_) | InstanceError::Unresponsive(_))) => {
            let message = if request.is_empty() {
                error.to_string()
            } else {
                format!("Could not open {} — {error}", shell_launch::books(request))
            };
            notice::show(Urgency::Failure, &message);
            Err(ExitCode::FAILURE)
        }
        // A link or a file of someone else's at the guard: the user removes it.
        Err(error @ (InstanceError::GuardLink { .. } | InstanceError::GuardAccess { .. })) => {
            alone(Some(format!(
                "Starting without the single-instance hand-off — {error}"
            )))
        }
        Err(error) => {
            eprintln!("Starting without the single-instance hand-off — {error}");
            alone(None)
        }
    }
}

fn main() -> ExitCode {
    lt_platform::allocator::fix_mmap_threshold();
    // The probe times the open from here, as close to the launch as the
    // program can see.
    let launched = std::time::Instant::now();
    let args = arguments().get_matches();
    if let Some(("import", sub)) = args.subcommand() {
        return import::run(sub);
    }
    if let Some(("plugins", sub)) = args.subcommand() {
        if args.ids().any(|id| {
            args.value_source(id.as_str()) == Some(clap::parser::ValueSource::CommandLine)
        }) {
            eprintln!("Put plugin options after `lt-app plugins`.");
            return ExitCode::from(2);
        }
        return plugins::run(sub);
    }
    if let Some(("library", sub)) = args.subcommand() {
        if args.ids().any(|id| {
            args.value_source(id.as_str()) == Some(clap::parser::ValueSource::CommandLine)
        }) {
            eprintln!("Put library options after `lt-app library`.");
            return ExitCode::from(2);
        }
        return library_cli::run(sub);
    }
    let profile = match selected_profile(&args) {
        Ok(profile) => profile,
        Err(code) => return code,
    };
    let launch = match ReaderLaunch::from_args_with(&args, profile.as_ref()) {
        Ok(launch) => launch,
        Err(error) => {
            notice::show(Urgency::Failure, &error.to_string());
            return ExitCode::from(2);
        }
    };
    let base = match std::env::current_dir() {
        Ok(base) => base,
        Err(error) => {
            notice::show(
                Urgency::Failure,
                &format!("Could not read the working directory — {error}"),
            );
            return ExitCode::from(2);
        }
    };
    let request = command_line_request(&args, &base);
    let probe = args
        .get_one::<ReaderProbeConfig>("probe")
        .map(|config| Probing {
            config: *config,
            out: args
                .get_one::<PathBuf>("probe-out")
                .expect("--probe requires --probe-out")
                .clone(),
            windows: usize::from(*args.get_one::<u8>("probe-windows").expect("defaulted")),
            launched,
        });
    let blank = args.get_flag("blank");
    let explicit_import = args.get_flag("import-wizard");
    let target = profile.as_ref().map(import::profile_target);
    if explicit_import && target.is_none() {
        notice::show(
            Urgency::Failure,
            "The import wizard needs a Leafturn profile.",
        );
        return ExitCode::from(2);
    }
    // Finder starts a launch with an empty command line and sends its books
    // once the program runs.
    let waits = shell_launch::waits(
        cfg!(target_os = "macos") && std::env::args_os().len() == 1,
        &request,
        blank,
        probe.is_some(),
        never_hands_off(&args),
    );
    if let Some(reasons) = launch_refusal(
        &request,
        &launch,
        blank || explicit_import || waits,
        probe.is_some(),
    ) {
        eprintln!("{reasons}\n{}", arguments().render_usage());
        notice::alert(Urgency::Failure, &reasons);
        return ExitCode::from(2);
    }
    // The running program holds the profile for as long as it listens; a
    // launch that runs alone holds it until it ends.
    let start = match launch_start(
        &args,
        request,
        blank,
        &base,
        probe.is_some(),
        target.as_ref(),
        waits,
    ) {
        Ok(start) => start,
        Err(code) => return code,
    };
    let reload_profile = target.is_some();
    let wizard = target.filter(|target| {
        explicit_import
            || (probe.is_none()
                && args.get_one::<PathBuf>("settings").is_none()
                && args.get_one::<PathBuf>("library").is_none()
                && target.needs_first_run_import())
    });
    // Re-read the profile under its lock. When the wizard runs, wait to load
    // the reader settings and library until the import has finished.
    let load = move || {
        if reload_profile {
            ReaderLaunch::from_args_with(&args, profile.as_ref())
        } else {
            Ok(launch)
        }
    };
    run(start, load, wizard, probe)
}

/// How a launch starts: with `request` and the session `start_session` gives
/// it, or, when it `waits` for the shell's books, once they arrive.
fn launch_start(
    args: &clap::ArgMatches,
    request: OpenRequest,
    blank: bool,
    base: &Path,
    probing: bool,
    target: Option<&lt_settings::neeview::apply::ProfileTarget>,
    waits: bool,
) -> Result<Start, ExitCode> {
    if waits {
        return Ok(Start::AfterShell(after_shell(
            args.clone(),
            base.to_path_buf(),
            target.cloned(),
        )));
    }
    let session = start_session(args, &request, blank, base, probing, target, &[])?;
    Ok(Start::Ready(request, session))
}

/// The decision of a launch that waits for the shell's books: it opens them,
/// or an empty window when none came, as a command line naming them would.
fn after_shell(
    args: clap::ArgMatches,
    base: PathBuf,
    target: Option<lt_settings::neeview::apply::ProfileTarget>,
) -> shell_launch::Decide {
    Box::new(move |urls| {
        let request = lt_platform::open_request_from_shell_urls(urls, &base, false);
        start_session(&args, &request, true, &base, false, target.as_ref(), urls)
            .map(|session| (request, session))
    })
}

/// Whether a launch never hands its books to a running program: it fails
/// while another session holds the profile, and otherwise becomes the
/// program later launches hand theirs to. An explicit import needs the
/// profile to itself. A launch with its own plugin directories must not hand
/// its books over, as the running program would open them without its
/// plugins.
fn never_hands_off(args: &clap::ArgMatches) -> bool {
    args.get_flag("import-wizard") || args.contains_id("plugin-dir")
}

/// A hidden measurement run: the reader windows, scripted and recorded.
struct Probing {
    config: ReaderProbeConfig,
    out: PathBuf,
    windows: usize,
    /// When the program started.
    launched: std::time::Instant,
}

fn extension_is(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

fn run(
    start: Start,
    load: impl FnOnce() -> Result<ReaderLaunch, book_open::LaunchError> + 'static,
    wizard: Option<lt_settings::neeview::apply::ProfileTarget>,
    probe: Option<Probing>,
) -> ExitCode {
    let failed = Arc::new(AtomicBool::new(false));
    let window_failed = Arc::clone(&failed);
    let wizard_failed = Arc::clone(&failed);
    // Why the reader did not start. Its alert waits until the event loop has
    // returned and the profile is let go, so a second launch meanwhile runs.
    let failure = std::rc::Rc::new(std::cell::Cell::new(None::<String>));
    let (window_failure, wizard_failure) =
        (std::rc::Rc::clone(&failure), std::rc::Rc::clone(&failure));
    // Requests that arrive while the program runs: a second launch's
    // hand-off, and the open events a macOS shell sends.
    let (outgoing, incoming) = async_channel::unbounded::<OpenRequest>();
    // The program holds the profile until `run` returns. Its address stays
    // published while it listens. The app's callbacks only borrow it.
    let launching = std::rc::Rc::new(shell_launch::Launch::new(start, outgoing));
    let (events, begun) = (
        std::rc::Rc::downgrade(&launching),
        std::rc::Rc::downgrade(&launching),
    );
    let app = gpui_kit::application().with_quit_mode(QuitMode::LastWindowClosed);
    app.on_open_urls(move |urls| {
        events
            .upgrade()
            .expect("the launch outlives the app")
            .receive(urls);
    });
    app.run(move |cx| {
        let begun = begun.upgrade().expect("the launch outlives the app");
        let request = match begun.begin() {
            Ok(request) => request,
            // Nothing to start, and nothing held: end with the decision's
            // code, success or failure, which quitting the macOS app would
            // replace with success.
            Err(code) => std::process::exit(i32::from(code != ExitCode::SUCCESS)),
        };
        let start = move |cx: &mut gpui_kit::App| {
            let result = load()
                .map_err(|error| error.to_string())
                .and_then(|launch| {
                    start_reader(launch, &request, incoming, probe, &window_failed, cx)
                });
            if let Err(error) = result {
                let message = format!("Could not start the reader: {error}");
                eprintln!("{message}");
                window_failure.set(Some(message));
                window_failed.store(true, Ordering::Relaxed);
                cx.quit();
            }
        };
        if let Some(target) = wizard {
            if let Err(error) = start_import_wizard(target, start, cx) {
                let message = format!("Could not open the import wizard: {error}");
                eprintln!("{message}");
                wizard_failure.set(Some(message));
                wizard_failed.store(true, Ordering::Relaxed);
                cx.quit();
            }
        } else {
            start(cx);
        }
    });
    drop(launching);
    if let Some(message) = failure.take() {
        notice::alert(Urgency::Failure, &message);
    }
    if failed.load(Ordering::Relaxed) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn start_import_wizard(
    target: lt_settings::neeview::apply::ProfileTarget,
    start: impl FnOnce(&mut gpui_kit::App) + 'static,
    cx: &mut gpui_kit::App,
) -> gpui_kit::Result<()> {
    let window = ImportWizardView::open(target, ImportWizardView::default_theme(), cx)?;
    let root = window.update(cx, |_, _, cx| cx.entity())?;
    let proceed = std::rc::Rc::new(std::cell::Cell::new(false));
    let finish = proceed.clone();
    cx.subscribe(&root, move |_, event: &ImportWizardEvent, cx| {
        finish.set(true);
        if matches!(event, ImportWizardEvent::Skipped) {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    })
    .detach();
    let mut start = Some(start);
    cx.on_window_closed(move |cx, id| {
        if id == window.window_id()
            && proceed.get()
            && let Some(start) = start.take()
        {
            start(cx);
        }
    })
    .detach();
    Ok(())
}

fn start_reader(
    launch: ReaderLaunch,
    request: &OpenRequest,
    incoming: async_channel::Receiver<OpenRequest>,
    probe: Option<Probing>,
    failed: &Arc<AtomicBool>,
    cx: &mut gpui_kit::App,
) -> Result<(), String> {
    let launch = launch.with_library().with_plugins();
    // A measurement run makes no network request.
    if probe.is_none() {
        // The fetch carries on alone; the reader never waits for it.
        let _ = launch.refresh_plugin_index();
    }
    launch.bind_open(cx);
    let windows = session::start(&launch, request, probe.as_ref().map(|p| p.windows), cx)
        .map_err(|error| error.to_string())?;
    session::serve(launch, incoming, cx);
    if let Some(probe) = probe {
        let file = std::fs::File::create(&probe.out)
            .map_err(|error| format!("Could not create {}: {error}", probe.out.display()))?;
        let flag = Arc::clone(failed);
        let task = ReaderProbe::new(
            windows,
            probe.config,
            Box::new(std::io::BufWriter::new(file)),
            cx,
        )
        .launched_at(probe.launched)
        .run(cx);
        cx.spawn(async move |_| {
            if let Err(error) = task.await {
                eprintln!("Recording failed: {error}");
                flag.store(true, Ordering::Relaxed);
            }
        })
        .detach();
    }
    Ok(())
}

#[cfg(test)]
fn open_window(
    path: PathBuf,
    launch: ReaderLaunch,
    cx: &mut gpui_kit::App,
) -> gpui_kit::Result<reader_window::ReaderWindow> {
    open_window_for(Opening::book(path), launch, cx)
}

fn open_probe_window(
    path: PathBuf,
    launch: ReaderLaunch,
    cx: &mut gpui_kit::App,
) -> gpui_kit::Result<gpui_kit::WindowHandle<ReaderView>> {
    open_bare_reader(Opening::book(path), launch, true, cx)
}

fn open_window_for(
    opening: Opening,
    launch: ReaderLaunch,
    cx: &mut gpui_kit::App,
) -> gpui_kit::Result<reader_window::ReaderWindow> {
    if let Some(store) = reader_window::available_workspace(&launch, cx) {
        gpui_kit::init(cx);
        return reader_window::open_workspace(&launch, opening, store, cx);
    }
    open_bare_reader(opening, launch, false, cx).map(Into::into)
}

/// Opens a reader window. An inactive reader is capped at GPUI's 30 fps; a
/// probe window keeps the display rate, as the spike B probe did, because a
/// headless compositor never focuses it (see `lt_ui::pacing`). It also opens
/// at its display's size, so a compositor that makes it fullscreen does not
/// resize it while the probe times its first frames.
fn open_bare_reader(
    opening: Opening,
    launch: ReaderLaunch,
    probing: bool,
    cx: &mut gpui_kit::App,
) -> gpui_kit::Result<gpui_kit::WindowHandle<ReaderView>> {
    gpui_kit::init(cx);
    let display = probing
        .then(|| cx.displays().first().map(|display| display.bounds()))
        .flatten();
    let bounds = display.unwrap_or_else(|| {
        let new = lt_layout::workspace::DEFAULT_WINDOW_SIZE;
        Bounds::centered(None, size(px(new.width), px(new.height)), cx)
    });
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(570.0), px(240.0))),
        inactive_frame_interval: inactive_frame_interval(if probing {
            WindowRole::Probe
        } else {
            WindowRole::Reader
        }),
        titlebar: Some(TitlebarOptions {
            title: Some(if opening.path.as_os_str().is_empty() {
                "Leafturn".into()
            } else {
                book_open::title(&opening.path).into()
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    lt_ui::window::open(options, cx, |window, cx| {
        cx.new(|cx| launch.reader_for(opening, window, cx))
    })
}

fn open(path: &Path, options: &OpenOptions, stills: Registry) -> Result<Book, String> {
    let is_folder = path.is_dir();
    let mut archives = Registry::default();
    if is_folder || options.zip.matches(path) || archive::is_worker_archive(path) {
        archives
            .register_zip(&options.zip)
            .expect("fresh registry accepts ZIP");
        archive::register_workers(&mut archives, path, &options.zip)?;
    }
    let nested = options.zip.nested;
    let book_options = lt_format_host::book::BookOptions {
        folder: FolderOptions {
            recursion: options.recursion,
            nested,
            ..FolderOptions::default()
        },
        nested,
        ..lt_format_host::book::BookOptions::default()
    };
    Book::open_with_options(path, &mut archives, stills, &book_options).map_err(|error| {
        let item = if is_folder { "folder" } else { "book" };
        format!("Could not open {item} — {error}")
    })
}

/// Either a still-image/archive book or a paged document book (PDF).
pub(crate) enum OpenedBook {
    Standard(Box<Book>),
    Pdf(Box<pdf::PdfBook>),
}

impl OpenedBook {
    pub(crate) fn count(&self) -> usize {
        match self {
            Self::Standard(book) => book.count(),
            Self::Pdf(book) => book.count(),
        }
    }

    pub(crate) fn order(&self) -> &lt_core::page_order::PageOrder {
        match self {
            Self::Standard(book) => book.order(),
            Self::Pdf(book) => book.order(),
        }
    }

    pub(crate) fn listing(&self) -> Arc<dyn PageListing> {
        match self {
            Self::Standard(book) => Arc::new(book.listing()),
            Self::Pdf(book) => Arc::new(book.listing()),
        }
    }

    pub(crate) fn name(&self, index: usize) -> Option<std::borrow::Cow<'_, str>> {
        match self {
            Self::Standard(book) => book.name(index),
            Self::Pdf(book) => book.name(index).map(std::borrow::Cow::Owned),
        }
    }

    pub(crate) fn label(
        &self,
        handle: lt_core::page_order::PageHandle,
    ) -> Option<std::borrow::Cow<'_, str>> {
        match self {
            Self::Standard(book) => book.label(handle),
            Self::Pdf(book) => book.label(handle).map(std::borrow::Cow::Owned),
        }
    }

    pub(crate) fn locator(
        &self,
        handle: lt_core::page_order::PageHandle,
    ) -> Option<lt_core::locator::PageLocator> {
        match self {
            Self::Standard(book) => book.locator(handle),
            Self::Pdf(book) => book.locator(handle),
        }
    }

    pub(crate) fn resolve(
        &self,
        locator: &lt_core::locator::PageLocator,
    ) -> lt_core::locator::Resolution<lt_core::page_order::PageHandle> {
        match self {
            Self::Standard(book) => book.resolve(locator),
            Self::Pdf(book) => book.resolve(locator),
        }
    }

    pub(crate) fn finish_listing(&mut self) -> Result<bool, BookError> {
        self.finish_listing_cancellable(&Arc::default())
    }

    fn finish_listing_cancellable(
        &mut self,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<bool, BookError> {
        match self {
            Self::Standard(book) => book.finish_listing_cancellable(cancelled),
            Self::Pdf(_) => Ok(false),
        }
    }

    fn is_listing_complete(&self) -> bool {
        match self {
            Self::Standard(book) => book.is_listing_complete(),
            Self::Pdf(_) => true,
        }
    }

    pub(crate) fn sort(&mut self, ordering: PageOrdering) {
        if let Self::Standard(book) = self {
            book.sort(ordering);
        }
    }
}

fn page_ordering(mode: PageSortMode) -> PageOrdering {
    match mode {
        PageSortMode::FileName => PageOrdering::FileName,
        PageSortMode::FileNameDescending => PageOrdering::FileNameDescending,
        _ => PageOrdering::Entry,
    }
}

struct ReaderBook {
    book: OpenedBook,
    policy: StillPolicy,
    providers: StillProviders,
    provider: Arc<str>,
    /// The per-book options resolved after consulting the journal.
    initial: Option<BookSetting>,
    /// Where a remembered book reopens.
    start: Option<StartPage>,
    /// Where reading is reported, if the library is open.
    journal: Option<remember::BookJournal>,
    /// Where the window's reader last settled, for a reload.
    position: adjacent::Position,
    /// The profile's thumbnail cache, if it opened.
    thumbnails: Option<Arc<lt_catalog::thumbnails::ThumbnailCache>>,
    /// The window title, when the book is not the one the window was asked
    /// for: the folder opened for one of its pictures.
    title: Option<String>,
    /// Remembered distant ZIP page shown provisionally before `finish_listing`.
    pending: Option<Box<remember::PendingResume>>,
    /// The current playlist's marks in this book, if the library is open.
    playlist: Option<playlist::BookPlaylist>,
}

impl ReaderBook {
    fn finish_listing_at(
        &mut self,
        anchor: usize,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Option<(NonZeroUsize, usize)>, String> {
        let OpenedBook::Standard(book) = &mut self.book else {
            return Ok(None);
        };
        book.select(anchor);
        if !book
            .finish_listing_cancellable(cancelled)
            .map_err(|error| error.to_string())?
        {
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

impl ScheduledBook for ReaderBook {
    fn initial_settings(&mut self) -> Option<BookSetting> {
        self.initial.take()
    }

    fn start(&self) -> Option<StartPage> {
        self.start
    }

    fn title(&self) -> Option<String> {
        self.title.clone()
    }

    fn is_provisional(&self) -> bool {
        self.pending.is_some()
    }

    fn listing_pending(&self) -> bool {
        self.pending.is_some() || !self.book.is_listing_complete()
    }

    fn shown(&mut self, shown: Shown<'_>) {
        if self.pending.is_some() {
            return;
        }
        *self
            .position
            .lock()
            .expect("position lock is never held across a panic") = Some((
            StartPage {
                index: shown.index,
                half: shown.half,
            },
            shown.setting.sort_mode,
        ));
        if let Some(playlist) = &self.playlist {
            playlist.shown(&self.book, shown.index);
        }
        if let Some(journal) = &self.journal
            && let Some(reading) = remember::reading(&self.book, &shown)
        {
            journal.record(reading);
        }
    }

    /// The listing, with the playlist's marks resolved against it the first
    /// time it is complete, so the reader that receives it draws them.
    fn listing(&self) -> Option<Arc<dyn PageListing>> {
        if self.pending.is_some() {
            return None;
        }
        if let Some(playlist) = &self.playlist
            && self.book.is_listing_complete()
        {
            playlist.resolve(&self.book);
        }
        Some(self.book.listing())
    }

    fn thumbnails(&self) -> Option<Arc<dyn lt_ui::reader::ThumbnailSource>> {
        if self.pending.is_some() {
            return None;
        }
        match &self.book {
            OpenedBook::Standard(book) => Some(Arc::new(thumbnails::BookThumbnails {
                reader: book.page_reader(),
                policy: self.policy.clone(),
                providers: self.providers.clone(),
                provider: Arc::clone(&self.provider),
                cache: self.thumbnails.clone(),
            })),
            OpenedBook::Pdf(book) => Some(book.thumbnails(self.thumbnails.clone())),
        }
    }

    fn job(
        &self,
        index: usize,
        quality: Quality,
        detail: Option<DetailHint>,
        urgency: DecodeUrgency,
        limits: Limits,
    ) -> Result<DecodeJob, String> {
        let book = match &self.book {
            OpenedBook::Pdf(book) => return book.job(index, quality, detail, urgency, limits),
            OpenedBook::Standard(book) => book,
        };
        let page = if let Some(pending) = &self.pending {
            if index != 0 {
                return Err("Page outside the current order".into());
            }
            Arc::clone(&pending.page)
        } else {
            let request = book
                .order()
                .request(index)
                .ok_or("Page outside the current order")?;
            Arc::new(
                book.page_decode(request)
                    .map_err(|error| error.to_string())?,
            )
        };
        let encoded = page.encoded_bytes();
        let encoded_limit = if page.member().is_some() {
            u64::from(MEMBER_BYTES)
        } else {
            LOCAL_STILL_BYTES
        };
        if encoded > encoded_limit {
            return Err("Image exceeds the encoded size limit".into());
        }
        let initial_input = input_credit(encoded, page.member().is_some());
        let input = match urgency {
            DecodeUrgency::PrefetchRetry(credit) | DecodeUrgency::Retry(credit) => {
                credit.input.max(initial_input)
            }
            _ => detail.map_or(initial_input, |info| info.input),
        };
        if matches!(urgency, DecodeUrgency::Visible | DecodeUrgency::Retry(_)) {
            page.validate().map_err(|error| error.to_string())?;
        }
        let root = page.root();
        let volume = root.stamp.id.map_or(0, |id| id.volume);
        let device = if page.serial() {
            Device::Serial(volume)
        } else {
            Device::Local(volume)
        };
        let key = DecodeKey {
            source: root.clone(),
            member: page.member().cloned(),
            provider: self.provider.clone(),
            name: Arc::from(page.name()),
            quality,
        };

        if let Some(detail) = detail
            && (detail.frame_bytes > detail.frame_limit || detail.scratch > 128 * MIB)
        {
            return Err("Full-resolution decode exceeds the provider limits. The preview remains available.".into());
        }

        let (frame, scratch, output, narrow) = if let Some(detail) = detail {
            let reserve = detail_reserve(&detail, input, urgency, limits);
            (
                reserve.frame,
                reserve.scratch,
                reserve.output,
                reserve.narrow,
            )
        } else {
            let visible = (24 * MIB).min(limits.scratch);
            let speculative = limits
                .prefetch
                .saturating_sub(input + PREVIEW_OUTPUT)
                .min(visible);
            let scratch = match urgency {
                DecodeUrgency::Prefetch => speculative,
                DecodeUrgency::PrefetchRetry(bytes) => bytes.scratch.unwrap_or(speculative),
                DecodeUrgency::Visible => visible,
                DecodeUrgency::Retry(bytes) => bytes.scratch.unwrap_or(visible),
            };
            (PREVIEW_FRAME_BYTES, scratch, PREVIEW_OUTPUT, false)
        };
        // Probing and container decompression have bounded buffers of their own.
        let scratch = scratch.max(STAGING_BYTES);
        let workspace = scratch - STAGING_BYTES;
        let mut service = DefaultHasher::new();
        encoded.max(1).ilog2().hash(&mut service);
        Path::new(page.name()).extension().hash(&mut service);
        page.member().map(std::mem::discriminant).hash(&mut service);
        quality.hash(&mut service);
        let [a, b, c, d, ..] = service.finish().to_le_bytes();
        let service = u32::from_le_bytes([a, b, c, d]);
        let budget = DecodeBudget {
            input: encoded,
            codec_input: Some(CodecInputBudget {
                reserved: input,
                required: codec_input_credit,
            }),
            scratch: workspace,
            frame,
            narrow,
        };
        let lease = Bytes {
            input,
            scratch,
            output,
        };
        let policy = self.policy.clone();
        let providers = self.providers.clone();
        let guard = page.read_guard();
        let data = Arc::new(move |cancelled, progress: ArchiveProgress| {
            let quality = match quality {
                Quality::Preview => DecodeQuality::Preview,
                Quality::Detail => DecodeQuality::Detail,
                Quality::Scaled(edge) => DecodeQuality::Scaled(edge),
            };
            let mut decoded = page
                .decode_with_member_progress(
                    &mut stills_with(policy.clone(), &providers),
                    quality,
                    budget,
                    cancelled,
                    |sample| progress.report(sample),
                )
                .map_err(|error| page_decode_failure(error, input))?;
            if let Some(regions) = decoded.regions.take() {
                return region_page(
                    decoded,
                    regions,
                    Arc::clone(&page),
                    policy.clone(),
                    providers.clone(),
                    budget,
                    lease,
                );
            }
            display_page(
                decoded,
                page.name().to_owned(),
                quality,
                lease,
                Some((&page, &policy, &providers)),
            )
        });
        Ok(DecodeJob {
            guard,
            key,
            work: Work {
                data: data as _,
                device,
                service,
                cpu: DECODE_CPU,
                bytes: lease,
            },
        })
    }

    fn sort(&mut self, mode: PageSortMode, anchor: usize) -> Option<usize> {
        if let Some(pending) = &mut self.pending {
            pending.sort_mode = mode;
            return Some(0);
        }
        let OpenedBook::Standard(book) = &mut self.book else {
            return None;
        };
        if !book.select(anchor) {
            return None;
        }
        book.sort(page_ordering(mode));
        book.order().ordinal(book.active()?)
    }

    fn finish_listing(&mut self, anchor: usize) -> Result<Option<(NonZeroUsize, usize)>, String> {
        self.finish_listing_at(anchor, &Arc::default())
    }

    fn settle_listing(
        &mut self,
        anchor: usize,
        book_setting: &BookSetting,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<Option<SettledListing>, String> {
        let Some(pending) = self.pending.as_ref() else {
            return self.finish_listing_at(anchor, cancelled).map(|settled| {
                settled.map(|(count, index)| SettledListing {
                    count,
                    index,
                    half: None,
                    reset_half: false,
                    same_page: false,
                })
            });
        };
        // Set the target ordering on the prefix before completing the
        // directory so the full order is built in one pass.
        self.book.sort(page_ordering(pending.sort_mode));
        self.book
            .finish_listing_cancellable(cancelled)
            .map_err(|error| {
                if error.is_mount_blocked() {
                    MOUNT_BLOCKED_NOTICE.to_owned()
                } else {
                    error.to_string()
                }
            })?;
        let pending = self
            .pending
            .take()
            .expect("pending resume stays present until finish_listing succeeds");
        let count = NonZeroUsize::new(self.book.count()).expect("a completed book has pages");
        let resolved =
            remember::resolve_resume(&self.book, &pending.memory, &pending.policy, book_setting);
        let (index, half) = resolved.map_or((0, None), |start| (start.index, start.half));
        let OpenedBook::Standard(book) = &mut self.book else {
            unreachable!("only a standard ZIP book has a pending resume");
        };
        let same_page = book
            .order()
            .request(index)
            .and_then(|request| book.page_decode(request).ok())
            .is_some_and(|settled| pending.page.same_zip_member(&settled));
        let reset_half = !same_page || half != pending.half;
        book.select(index);
        Ok(Some(SettledListing {
            count,
            index,
            half,
            reset_half,
            same_page,
        }))
    }
}

fn page_decode_failure(error: BookError, input: u64) -> DecodeFailure {
    match error {
        BookError::InputRequired(required) => DecodeFailure::Credit {
            bytes: DecodeCredit {
                input: required,
                scratch: None,
            },
            error: error.to_string(),
        },
        BookError::ScratchRequired(required) => DecodeFailure::Credit {
            bytes: DecodeCredit {
                input,
                scratch: Some(required.saturating_add(STAGING_BYTES)),
            },
            error: error.to_string(),
        },
        _ if error.is_mount_blocked() => DecodeFailure::Blocked,
        _ => DecodeFailure::Page(error.to_string()),
    }
}

fn input_credit(encoded: u64, archive_member: bool) -> u64 {
    if archive_member {
        encoded + encoded.next_power_of_two()
    } else {
        u64::try_from(lt_format_api::MAX_PROBE_HEAD).unwrap()
    }
}

fn codec_input_credit(provider: &str, head: &[u8], encoded: u64, archive_member: bool) -> u64 {
    let initial = input_credit(encoded, archive_member);
    initial
        + match provider {
            lt_image::ImageProvider::ID if archive_member => {
                lt_image::ImageProvider::metadata_credit(head, encoded)
            }
            lt_image::ImageProvider::ID => {
                lt_image::ImageProvider::local_input_credit(head, encoded)
            }
            // The sealed snapshot survives both phases. The spool buffer
            // is gone before the worker parses and converts the document.
            #[cfg(target_os = "linux")]
            lt_image::SvgProvider::ID => {
                encoded
                    + u64::from(lt_format_api::MAX_READ_BYTES)
                        .max(lt_image::SvgProvider::input_credit(encoded))
            }
            #[cfg(not(target_os = "linux"))]
            lt_image::SvgProvider::ID => lt_image::SvgProvider::input_credit(encoded),
            _ => 0,
        }
}

#[cfg(test)]
fn still_version(policy: &StillPolicy) -> Arc<str> {
    still_version_with(policy, &StillProviders::builtin(true))
}

/// What decoded pages are cached under: every provider [`stills_with`]
/// registers, the policy and the started plugins' payload hashes.
fn still_version_with(policy: &StillPolicy, providers: &StillProviders) -> Arc<str> {
    still_version_of(
        &stills_with(policy.clone(), providers),
        providers.plugins.fingerprint(),
    )
}

/// What pages `stills` decodes are cached under: the ID and version of each
/// provider it holds, in ID order, then its still policy, the colour
/// pipeline's revision and `plugins`, the started plugins' payload hashes.
/// IDs and versions are quoted, so no provider's text can pass for another
/// set's.
fn still_version_of(stills: &Registry, plugins: &str) -> Arc<str> {
    let named: String = stills
        .providers()
        .map(|info| format!("{:?}@{:?};", info.id, info.version))
        .collect();
    let policy = &stills.still_policy;
    format!(
        "{named}{:?};{};icc-srgb-v1;plugins:{plugins}",
        policy.maximum_source_size, policy.use_pixel_aspect
    )
    .into()
}

/// What a detail job reserves, and whether it decodes narrowed to `Rgba8`.
#[derive(Clone, Copy, Debug)]
struct DetailReserve {
    frame: u64,
    scratch: u64,
    output: u64,
    narrow: bool,
}

/// The detail reserve of a page at its own depth, or narrowed to `Rgba8`
/// when the scheduler would refuse that but take the narrowed one. Narrowing
/// shrinks only the output, so a page refused for its input or scratch keeps
/// its depth for when it is asked for again.
///
/// The groups mirror the reader's: it asks for speculative detail as
/// `Imminent` work, held to the prefetch credit, and for visible detail as
/// foreground work. It carries a prefetched detail onto the screen with the
/// prefetch's urgency, so that detail keeps the prefetch's work and depth.
fn detail_reserve(
    detail: &DetailHint,
    input: u64,
    urgency: DecodeUrgency,
    limits: Limits,
) -> DetailReserve {
    let scratch = detail.scratch.saturating_add(STAGING_BYTES);
    let group = match urgency {
        DecodeUrgency::Prefetch | DecodeUrgency::PrefetchRetry(_) => Group::Imminent,
        DecodeUrgency::Visible | DecodeUrgency::Retry(_) => Group::VisibleRefinement,
    };
    let admits = |output| {
        let bytes = Bytes {
            input,
            scratch,
            output,
        };
        limits.admits(bytes, DECODE_CPU, group)
    };
    match detail.narrowed {
        Some(narrowed) if !admits(detail.peak_output) && admits(narrowed.peak_output) => {
            DetailReserve {
                frame: narrowed.frame_bytes,
                scratch,
                output: narrowed.peak_output,
                narrow: true,
            }
        }
        _ => DetailReserve {
            frame: detail.frame_bytes,
            scratch,
            output: detail.peak_output,
            narrow: false,
        },
    }
}

fn pyramid_bytes(pyramid: &Pyramid) -> u64 {
    (0..=pyramid.top_level())
        .map(|level| {
            let size = pyramid.level(level);
            u64::from(size.width) * u64::from(size.height) * 4
        })
        .sum()
}

#[cfg(test)]
fn stills(policy: StillPolicy) -> Registry {
    stills_with(policy, &StillProviders::builtin(true))
}

/// A registry of the still-image providers: the built-ins, the scene and
/// video-page workers when they run, then the started plugins, which share
/// one instance across every registry. [`still_version_of`] names each of
/// them.
fn stills_with(policy: StillPolicy, providers: &StillProviders) -> Registry {
    let mut stills = Registry::default();
    stills.still_policy = policy;
    register(
        &mut stills,
        Box::new(lt_png::PngProvider::reader()),
        Executor::Builtin,
    );
    register(
        &mut stills,
        Box::new(lt_image::ImageProvider::reader()),
        Executor::Builtin,
    );
    scene::register(&mut stills);
    if providers.svg {
        #[cfg(target_os = "linux")]
        register(
            &mut stills,
            Box::new(svg::SvgWorker::default()),
            Executor::Worker,
        );
        #[cfg(not(target_os = "linux"))]
        register(
            &mut stills,
            Box::new(lt_image::SvgProvider::new(lt_image::SvgFonts::System)),
            Executor::Builtin,
        );
    }
    #[cfg(target_os = "linux")]
    if let Some(worker) = video_pages() {
        register(&mut stills, Box::new(worker), Executor::Worker);
    }
    providers.plugins.register_into(&mut stills);
    stills
}

fn animations(policy: StillPolicy, workspace: u64, describe_only: bool) -> Registry {
    let mut registry = Registry::default();
    registry.still_policy = policy;
    let provider = lt_image::AnimatedProvider::with_workspace_limit(workspace);
    let provider = if describe_only {
        provider.describe_only()
    } else {
        provider
    };
    register(&mut registry, Box::new(provider), Executor::Builtin);
    registry
}

struct AppPageAnimation {
    page: Arc<PageDecode>,
    policy: StillPolicy,
    container: lt_format_host::animation::Container,
    color: lt_format_api::ColorInfo,
    icc_profile: Option<Arc<[u8]>>,
    orientation: u8,
}

struct AppAnimationFrames {
    opened: lt_format_host::book::AnimationSession,
    pipeline: ColorPipeline,
}

impl AppPageAnimation {
    fn session(
        &self,
        allowance: u64,
        cancelled: &Arc<AtomicBool>,
        describe_only: bool,
    ) -> Result<lt_format_host::book::AnimationSession, String> {
        let workspace = allowance.saturating_sub(STAGING_BYTES);
        let input = input_credit(self.page.encoded_bytes(), self.page.member().is_some());
        let budget = DecodeBudget {
            input: self.page.encoded_bytes(),
            codec_input: Some(CodecInputBudget {
                reserved: input,
                required: codec_input_credit,
            }),
            scratch: workspace,
            frame: 64 * MIB,
            narrow: false,
        };
        self.page
            .open_animation(
                &mut animations(self.policy.clone(), workspace, describe_only),
                budget,
                cancelled,
            )
            .map_err(|error| error.to_string())
    }
}

impl lt_ui::reader::animation::AnimationFrames for AppAnimationFrames {
    fn description(&self) -> &lt_format_api::Description {
        &self.opened.description
    }

    fn frame(&mut self, index: usize) -> Result<lt_raster::image::Bgra8Image, String> {
        let frame = lt_format_host::animation::decode_frame(
            &mut *self.opened.session,
            &self.opened.description,
            index,
            64 * MIB,
        )
        .map_err(|error| error.to_string())?;
        self.pipeline.convert_to_oriented_bgra(
            frame.shape.width,
            frame.shape.height,
            frame.shape.format,
            frame.pixels,
            self.opened.description.orientation,
        )
    }

    fn conversion_workspace(&self) -> u64 {
        let description = &self.opened.description;
        // The still path's model: the presented plane where the frame
        // cannot be turned or converted in place, and one chunk of linear
        // light when colour-managed.
        self.pipeline.oriented_bgra_workspace(
            description.width,
            description.height,
            description.format,
            description.orientation,
        )
    }
}

impl lt_ui::reader::animation::PageAnimation for AppPageAnimation {
    fn container(&self) -> lt_format_host::animation::Container {
        self.container
    }

    fn input(&self) -> lt_ui::reader::animation::AnimationInput {
        let volume = self.page.root().stamp.id.map_or(0, |id| id.volume);
        let device = if self.page.serial() {
            Device::Serial(volume)
        } else {
            Device::Local(volume)
        };
        let encoded = self.page.encoded_bytes();
        let member = self.page.member().is_some();
        lt_ui::reader::animation::AnimationInput {
            device,
            input: input_credit(encoded, member),
            retained: if member { encoded } else { 0 },
            guard: self.page.read_guard(),
        }
    }

    fn open(
        &self,
        allowance: u64,
        cancelled: &Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Box<dyn lt_ui::reader::animation::AnimationFrames>, String> {
        let mut opened = self.session(allowance, cancelled, false)?;
        // Use the still's source tags for both presentations, with the
        // alpha mode of the animation's composited output.
        opened.description.orientation = self.orientation;
        let pipeline = ColorPipeline::sdr_srgb(ColorMetadata {
            info: self.color,
            alpha: opened.description.alpha,
            icc_profile: self.icc_profile.as_deref(),
        });
        Ok(Box::new(AppAnimationFrames { opened, pipeline }))
    }

    fn measure(
        &self,
        allowance: u64,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<lt_format_api::Description, String> {
        Ok(self.session(allowance, cancelled, true)?.description)
    }
}

struct AppPageVector {
    page: Arc<PageDecode>,
    policy: StillPolicy,
    providers: StillProviders,
    intrinsic: (u32, u32),
    native_size: (u32, u32),
}

impl lt_ui::reader::vector::PageVector for AppPageVector {
    fn intrinsic_size(&self) -> (u32, u32) {
        self.intrinsic
    }

    fn raster_size(&self) -> (u32, u32) {
        self.native_size
    }

    fn job(
        &self,
        edge: u32,
        credit: Option<DecodeCredit>,
        limits: Limits,
    ) -> Result<DecodeJob, String> {
        use lt_ui::reader::vector::{MAX_VECTOR_BYTES, MAX_VECTOR_EDGE, max_edge_within};

        let edge = max_edge_within(
            self.native_size,
            edge.min(MAX_VECTOR_EDGE),
            MAX_VECTOR_BYTES,
        );
        if edge == 0 {
            return Err("SVG has no renderable size".into());
        }
        let (width, height) =
            lt_format_api::vector_size(self.native_size.0, self.native_size.1, edge);
        let pyramid = Pyramid::new(width, height, TileGrid::DEFAULT);
        let output = pyramid_bytes(&pyramid) + TileGrid::DEFAULT.sprite_bytes();
        let encoded = self.page.encoded_bytes();
        let initial = input_credit(encoded, self.page.member().is_some());
        let input = credit.map_or(initial, |credit| credit.input.max(initial));
        let scratch = credit
            .and_then(|credit| credit.scratch)
            .unwrap_or((24 * MIB).min(limits.scratch))
            .max(STAGING_BYTES);
        let budget = DecodeBudget {
            input: encoded,
            codec_input: Some(CodecInputBudget {
                reserved: input,
                required: codec_input_credit,
            }),
            scratch: scratch - STAGING_BYTES,
            frame: u64::from(width) * u64::from(height) * 4,
            narrow: false,
        };
        let root = self.page.root();
        let volume = root.stamp.id.map_or(0, |id| id.volume);
        let device = if self.page.serial() {
            Device::Serial(volume)
        } else {
            Device::Local(volume)
        };
        let lease = Bytes {
            input,
            scratch,
            output,
        };
        let page = Arc::clone(&self.page);
        let policy = self.policy.clone();
        let providers = self.providers.clone();
        let data = Arc::new(move |cancelled, _| {
            let quality = DecodeQuality::Scaled(edge);
            let decoded = page
                .decode(
                    &mut stills_with(policy.clone(), &providers),
                    quality,
                    budget,
                    cancelled,
                )
                .map_err(|error| page_decode_failure(error, input))?;
            display_page(decoded, page.name().to_owned(), quality, lease, None)
        });
        Ok(DecodeJob {
            key: DecodeKey {
                source: root.clone(),
                member: self.page.member().cloned(),
                provider: still_version_with(&self.policy, &self.providers),
                name: Arc::from(self.page.name()),
                quality: Quality::Scaled(edge),
            },
            guard: self.page.read_guard(),
            work: Work {
                data,
                device,
                service: edge.div_ceil(512),
                cpu: 1,
                bytes: lease,
            },
        })
    }
}

/// The media pack's page worker, started on first use and shared by every
/// still registry, so a video is a page that shows its poster. `None` when
/// the pack is not installed or does not start; videos are then not pages.
#[cfg(target_os = "linux")]
fn video_pages() -> Option<lt_format_host::worker::WorkerProvider> {
    static WORKER: std::sync::OnceLock<Option<lt_format_host::worker::WorkerProvider>> =
        std::sync::OnceLock::new();
    WORKER
        .get_or_init(|| video_page_program().and_then(start_video_pages))
        .clone()
}

#[cfg(target_os = "linux")]
fn video_page_program() -> Option<PathBuf> {
    sidecar_program(
        std::env::var_os("LEAFTURN_MEDIA_WORKER"),
        std::env::current_exe(),
        "lt-media-format",
    )
}

#[cfg(target_os = "linux")]
fn video_stream_program() -> Option<PathBuf> {
    static PROGRAM: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    PROGRAM
        .get_or_init(|| stream_program(&video_page_program()?))
        .clone()
}

/// The media pack's stream worker: `lt-media-worker` beside its page
/// worker, when it is there.
#[cfg(target_os = "linux")]
fn stream_program(page_program: &Path) -> Option<PathBuf> {
    let program = page_program.with_file_name("lt-media-worker");
    program.is_file().then_some(program)
}

/// A video page's player: the media pack's stream worker over the page's
/// file or archive member, playing to the default audio output.
#[cfg(target_os = "linux")]
struct AppPageVideo {
    page: Arc<lt_format_host::book::PageDecode>,
    worker: PathBuf,
}

#[cfg(target_os = "linux")]
impl lt_ui::reader::video::PageVideo for AppPageVideo {
    fn prepare(
        &self,
        cancel: &lt_format_host::stream::StreamCancel,
    ) -> Result<lt_format_host::stream::PreparedStream, String> {
        self.page
            .prepare_video(self.worker.clone(), cancel)
            .map_err(|error| error.to_string())
    }

    fn sink(
        &self,
        format: lt_format_api::stream::AudioFormat,
    ) -> Option<Box<dyn lt_format_host::stream::PcmSink>> {
        lt_format_host::stream::pulse::PulseSink::open_default(
            "Leafturn video",
            format,
            std::time::Duration::from_millis(100),
        )
        .ok()
        .map(|sink| Box::new(sink) as Box<dyn lt_format_host::stream::PcmSink>)
    }
}

/// Starts the page worker at `program`, reading videos in place.
#[cfg(target_os = "linux")]
fn start_video_pages(program: PathBuf) -> Option<lt_format_host::worker::WorkerProvider> {
    use lt_format_host::worker::{WorkerProvider, WorkerSpec};

    let mut spec = WorkerSpec::new(program.clone());
    spec.large_sources = true;
    WorkerProvider::start(spec)
        .inspect_err(|error| {
            eprintln!(
                "Videos are not pages: the media pack at {} did not start — {error}",
                program.display()
            );
        })
        .ok()
}

/// A helper program: the one `configured` names (from its environment
/// variable), or `name` beside this one, when the file exists.
#[cfg(target_os = "linux")]
fn sidecar_program(
    configured: Option<std::ffi::OsString>,
    current_exe: std::io::Result<PathBuf>,
    name: &str,
) -> Option<PathBuf> {
    let program = match configured {
        Some(path) => PathBuf::from(path),
        None => current_exe.ok()?.with_file_name(name),
    };
    std::fs::canonicalize(program)
        .ok()
        .filter(|program| program.is_file())
}

#[cfg(test)]
fn load_page(book: &mut Book, request: PageRequest) -> Result<LoadedPage, String> {
    let page = book
        .decode_request(request)
        .map_err(|error| error.to_string())?;
    let name = book
        .label(request.handle())
        .expect("decoded page is in the book")
        .into_owned();
    // The book's own decode holds its frame without a scheduler lease.
    let unbounded = Bytes {
        input: 0,
        scratch: u64::MAX,
        output: u64::MAX,
    };
    display_page(page, name, DecodeQuality::Detail, unbounded, None)
        .map(|output| output.page)
        .map_err(|failure| format!("{failure:?}"))
}

/// Fails with a credit for more scratch when turning a decoded frame of
/// `frame` bytes into what the page shows would take more than `lease` holds,
/// `workspace` being what the conversion takes beside the frame. The
/// provider has returned and released its workspace by then, so the
/// conversion may use the job's scratch as well as its output.
fn within_lease(frame: u64, workspace: u64, lease: Bytes) -> Result<(), DecodeFailure> {
    let needed = frame.saturating_add(workspace);
    let held = lease.output.saturating_add(lease.scratch);
    if needed <= held {
        return Ok(());
    }
    let shortfall = needed - held;
    Err(DecodeFailure::Credit {
        bytes: DecodeCredit {
            input: lease.input,
            scratch: Some(lease.scratch + shortfall),
        },
        error: format!(
            "Presenting the page needs {} MiB beyond its decode lease",
            shortfall.div_ceil(MIB)
        ),
    })
}

fn region_page(
    decoded: lt_format_host::book::DecodedPage,
    regions: lt_format_host::book::RegionDecode,
    page: Arc<PageDecode>,
    policy: StillPolicy,
    providers: StillProviders,
    mut budget: DecodeBudget,
    lease: Bytes,
) -> Result<DecodeOutput, DecodeFailure> {
    let input = lease.input;
    let frame = decoded.frame;
    let pipeline = Arc::new(ColorPipeline::sdr_srgb(ColorMetadata {
        info: decoded.color,
        alpha: frame.shape.alpha,
        icc_profile: decoded.icc_profile.as_deref(),
    }));
    within_lease(
        frame.pixels.len() as u64,
        pipeline.oriented_bgra_workspace(
            frame.shape.width,
            frame.shape.height,
            frame.shape.format,
            decoded.orientation,
        ),
        lease,
    )?;
    let preview = pipeline
        .convert_to_oriented_bgra(
            frame.shape.width,
            frame.shape.height,
            frame.shape.format,
            frame.pixels,
            decoded.orientation,
        )
        .map_err(DecodeFailure::Page)?;
    let bytes = preview.as_bytes().len() as u64;
    let name = page.name().to_owned();
    let size = regions.size;
    budget.scratch = regions.limits.workspace;
    budget.frame =
        TileGrid::DEFAULT.sprite_pixels() * u64::from(regions.format().bytes_per_pixel());
    let edge = TileGrid::DEFAULT.sprite_edge();
    let read = TileRead {
        input,
        // The validated frame and orientation can overlap before publication,
        // and the colour conversion runs beside the decoded region.
        scratch: STAGING_BYTES
            + regions.limits.workspace
            + budget.frame
            + pipeline.rgba8_workspace(edge, edge, regions.format()),
        volume: page.root().stamp.id.map_or(0, |id| id.volume),
        serial: page.serial(),
    };
    let guard = page.read_guard();
    let diagnostics = pipeline.diagnostics().clone();
    let tile_pipeline = Arc::clone(&pipeline);
    let sprites = RegionSprites::new(
        size,
        decoded.detail_size,
        preview,
        decoded.orientation,
        read,
        regions.limits.chunks,
        Box::new(move |xs, ys, cancelled| {
            let tile = page
                .decode_samples(
                    &mut stills_with(policy.clone(), &providers),
                    &regions,
                    xs,
                    ys,
                    budget,
                    cancelled,
                )
                .map_err(|error| error.to_string())?;
            tile_pipeline.convert_to_rgba8(
                tile.shape.width,
                tile.shape.height,
                tile.shape.format,
                tile.pixels,
            )
        }),
    )
    .with_guard(guard)
    .with_color_diagnostics(diagnostics);
    Ok(DecodeOutput {
        page: LoadedPage {
            animation: None,
            video: None,
            vector: None,
            name,
            pixel_aspect: decoded.pixel_aspect,
            sprites: Arc::new(sprites),
        },
        bytes,
        display_size: decoded.display_size,
        detail: None,
    })
}

fn display_page(
    page: lt_format_host::book::DecodedPage,
    name: String,
    quality: DecodeQuality,
    lease: Bytes,
    source: Option<(&Arc<PageDecode>, &StillPolicy, &StillProviders)>,
) -> Result<DecodeOutput, DecodeFailure> {
    use lt_raster::source::SpriteSource as _;

    let input = lease.input;
    let frame = page.frame;
    let (width, height) = (frame.shape.width, frame.shape.height);
    let (w, h) = page.detail_size;
    let pipeline = ColorPipeline::sdr_srgb(ColorMetadata {
        info: page.color,
        alpha: frame.shape.alpha,
        icc_profile: page.icc_profile.as_deref(),
    });
    let detail = (quality == DecodeQuality::Preview && (w, h) != (width, height)).then(|| {
        let rotated = (5..=8).contains(&page.orientation);
        let oriented_size = if rotated { (h, w) } else { (w, h) };
        // The presented BGRA plane, and room for the frame fitted in its own
        // format, should shrinking it to a much smaller size move it.
        let fitted_plane = u64::from(w) * u64::from(h) * 4;
        let pyramid = Pyramid::new(w, h, TileGrid::DEFAULT);
        let assembly = (if rotated {
            2 * fitted_plane
        } else {
            fitted_plane
        })
        .max(pyramid_bytes(&pyramid) + TileGrid::DEFAULT.sprite_bytes());
        // The detail frame at its fitted size, then what turning it into
        // sprites holds beside it, colour conversion included.
        let peak_output = |frame_bytes: u64, format: PixelFormat| {
            let fitted = u64::from(w) * u64::from(h) * u64::from(format.bytes_per_pixel());
            let resizing = if (w, h) == page.native_size {
                0
            } else {
                fitted
            };
            let conversion =
                fitted + pipeline.level_sprites_workspace(w, h, format, page.orientation);
            (frame_bytes + resizing).max(assembly).max(conversion)
        };
        let format = frame.shape.format;
        let narrowed = (format == PixelFormat::Rgba16).then(|| {
            let (native_w, native_h) = page.native_size;
            let frame_bytes = u64::from(native_w)
                * u64::from(native_h)
                * u64::from(PixelFormat::Rgba8.bytes_per_pixel());
            NarrowedDetail {
                frame_bytes,
                peak_output: peak_output(frame_bytes, PixelFormat::Rgba8),
            }
        });
        DetailHint {
            input,
            oriented_size,
            frame_bytes: page.native_frame_bytes,
            frame_limit: frame_limit(format),
            peak_output: peak_output(page.native_frame_bytes, format),
            scratch: page.scratch_bytes,
            narrowed,
        }
    });
    within_lease(
        frame.pixels.len() as u64,
        pipeline.level_sprites_workspace(width, height, frame.shape.format, page.orientation),
        lease,
    )?;
    let sprites = pipeline
        .build_level_sprites(
            width,
            height,
            frame.shape.format,
            frame.pixels,
            page.orientation,
        )
        .map_err(DecodeFailure::Page)?;
    let bytes = pyramid_bytes(sprites.pyramid());
    let final_pyramid = detail.is_none();
    #[cfg(target_os = "linux")]
    let video = (final_pyramid && page.video)
        .then(|| {
            let (decode, _, _) = source?;
            Some(Arc::new(AppPageVideo {
                page: Arc::clone(decode),
                worker: video_stream_program()?,
            }) as Arc<dyn lt_ui::reader::video::PageVideo>)
        })
        .flatten();
    #[cfg(not(target_os = "linux"))]
    let video = None;
    let animation = final_pyramid
        .then(|| {
            let anim = page.animation?;
            let (decode, policy, _) = source?;
            Some(Arc::new(AppPageAnimation {
                page: Arc::clone(decode),
                policy: policy.clone(),
                container: anim.container,
                color: page.color,
                icc_profile: page.icc_profile.clone(),
                orientation: page.orientation,
            })
                as Arc<dyn lt_ui::reader::animation::PageAnimation>)
        })
        .flatten();
    // An SVG preview can sharpen at the viewport's scale even when its
    // intrinsic raster is too large for the decoded cache.
    let vector = page
        .vector
        .then(|| {
            let (decode, policy, providers) = source?;
            let rotated = (5..=8).contains(&page.orientation);
            let intrinsic = if rotated {
                (page.detail_size.1, page.detail_size.0)
            } else {
                page.detail_size
            };
            Some(Arc::new(AppPageVector {
                page: Arc::clone(decode),
                policy: policy.clone(),
                providers: providers.clone(),
                intrinsic,
                native_size: page.native_size,
            }) as Arc<dyn lt_ui::reader::vector::PageVector>)
        })
        .flatten();
    Ok(DecodeOutput {
        page: LoadedPage {
            animation,
            video,
            vector,
            name,
            pixel_aspect: page.pixel_aspect,
            sprites: Arc::new(sprites),
        },
        bytes,
        display_size: page.display_size,
        detail,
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

#[cfg(test)]
#[path = "../../../fixtures/large-stills/tiled_tiff.rs"]
mod tiled_fixture;

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/kill-test")
            .join(name)
    }

    #[test]
    fn skipping_first_run_closes_the_wizard_and_starts_the_reader() {
        let directory = tempfile::tempdir().unwrap();
        let target = lt_settings::neeview::apply::ProfileTarget::single(directory.path());
        assert!(target.needs_first_run_import());
        let started = std::rc::Rc::new(std::cell::Cell::new(false));
        let ready = started.clone();
        let app = gpui_kit::TestAppContext::single();
        let window = app.update(|cx| {
            start_import_wizard(target.clone(), move |_| ready.set(true), cx).unwrap();
            cx.windows()
                .into_iter()
                .next()
                .unwrap()
                .downcast::<ImportWizardView>()
                .unwrap()
        });
        app.run_until_parked();
        assert!(!started.get());
        app.update(|cx| window.update(cx, |wizard, _, cx| wizard.skip(cx)).unwrap());
        app.run_until_parked();
        assert!(started.get());
        assert!(!target.needs_first_run_import());
        assert!(app.update(|cx| cx.windows().is_empty()));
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
        let mut reader = scheduled_book(&fixture("sample.cbz"));
        assert_eq!(reader.sort(PageSortMode::Entry, 3), None);
        let selected = reader.book.order().request(2).unwrap().handle();
        let locator = reader.book.locator(selected).unwrap();
        let index = reader.sort(PageSortMode::FileName, 2).unwrap();
        assert_eq!(index, 1);
        let sorted = reader.book.order().request(index).unwrap();
        assert_eq!(sorted.handle(), selected);
        assert_eq!(reader.book.locator(selected), Some(locator));
        let OpenedBook::Standard(book) = &mut reader.book else {
            panic!("expected standard book");
        };
        assert_eq!(
            book.decode_request(sorted).unwrap().frame.pixels[..4],
            [0xed, 0xdc, 0xcf, 0xff]
        );
        let index = reader
            .sort(PageSortMode::FileNameDescending, index)
            .unwrap();
        assert_eq!(index, 2);
        assert_eq!(reader.book.name(0).as_deref(), Some("chapter/page 2.PNG"));
        let sorted = reader.book.order().request(index).unwrap();
        assert_eq!(sorted.handle(), selected);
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

    pub(super) fn scheduled_book(path: &Path) -> ReaderBook {
        let policy = StillPolicy::default();
        let provider = still_version(&policy);
        let book = OpenedBook::Standard(Box::new(
            open(path, &OpenOptions::default(), stills(policy.clone())).unwrap(),
        ));
        ReaderBook {
            book,
            policy,
            providers: StillProviders::builtin(true),
            provider,
            initial: None,
            start: None,
            journal: None,
            position: adjacent::Position::default(),
            thumbnails: None,
            title: None,
            pending: None,
            playlist: None,
        }
    }

    #[test]
    fn a_replaced_archive_cannot_request_its_resident_preview() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("book.cbz");
        std::fs::copy(fixture("sample.cbz"), &path).unwrap();
        let book = scheduled_book(&path);
        let limits = Limits::default();
        let prefetch = book
            .job(0, Quality::Preview, None, DecodeUrgency::Prefetch, limits)
            .unwrap();
        assert!((prefetch.work.data)(Arc::new(AtomicBool::new(false)), Default::default()).is_ok());

        std::fs::write(&path, "changed archive").unwrap();
        let result = book.job(0, Quality::Preview, None, DecodeUrgency::Visible, limits);
        assert!(matches!(result, Err(error) if error.contains("changed since listing")));
    }

    #[test]
    fn a_large_local_tiff_admits_tiles_without_a_full_frame_job() {
        use lt_core::pyramid::TileKey;
        use std::io::Write as _;

        let fixture = tiled_fixture::GeneratedTiff::new(24_000, 16_000, 512, 6);
        let file = tempfile::Builder::new().suffix(".tiff").tempfile().unwrap();
        let mut prefix = vec![0; 64 << 10];
        fixture.read(0, &mut prefix);
        file.as_file().write_all(&prefix).unwrap();
        file.as_file().set_len(fixture.len()).unwrap();

        let book = scheduled_book(file.path());
        let limits = Limits::low_memory();
        let make = |urgency| {
            book.job(0, Quality::Preview, None, urgency, limits)
                .unwrap()
        };
        let run =
            |job: DecodeJob| (job.work.data)(Arc::new(AtomicBool::new(false)), Default::default());
        let smaller_tiff =
            codec_input_credit(lt_image::ImageProvider::ID, b"II*\0", 20 * MIB, false);
        assert!(smaller_tiff < limits.input);
        let initial = make(DecodeUrgency::Visible);
        assert_eq!(initial.key.source.stamp.size, fixture.len());
        let Err(DecodeFailure::Credit { bytes, .. }) = run(initial) else {
            panic!("an unfunded TIFF directory was opened");
        };
        let preview = make(DecodeUrgency::Retry(bytes));
        let input = preview.work.bytes.input;
        assert!(input < limits.input);
        let output = run(preview).unwrap();
        assert!(output.detail.is_none());
        assert_eq!(output.display_size, (16_000.0, 24_000.0));
        let sprites = output.page.sprites;
        let key = TileKey {
            level: 0,
            col: 31,
            row: 47,
        };
        let read = sprites.tile_read(key).unwrap();
        assert_eq!(read.input, input);
        assert!(read.scratch < limits.scratch);
        assert!(!read.serial);
        let result = sprites
            .decode_sprite(key, &Arc::new(AtomicBool::new(false)))
            .unwrap();
        assert_eq!(result.pixel(511, 511), [0, 0, 0, 255]);
        file.as_file().set_len(fixture.len() + 1).unwrap();
        let result = sprites.decode_sprite(key, &Arc::new(AtomicBool::new(false)));
        assert!(matches!(result, Err(error) if error == BookError::Changed.to_string()));
    }

    #[test]
    fn large_jpeg_metadata_is_charged_before_the_provider_opens() {
        use image::ImageEncoder as _;
        use lt_sched::still::{Demand, Group, Scheduler, Subscriber, Subscription};
        use std::time::Duration;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("profile.jpg");
        let file = std::fs::File::create(&path).unwrap();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(file);
        encoder.set_icc_profile(vec![42; 4 << 20]).unwrap();
        encoder
            .encode(&[88], 1, 1, image::ExtendedColorType::L8)
            .unwrap();
        let book = scheduled_book(&path);
        let encoded = std::fs::metadata(&path).unwrap().len();
        let limits = Limits::low_memory();
        let make = |urgency, limits| {
            book.job(0, Quality::Preview, None, urgency, limits)
                .unwrap()
        };
        let run =
            |job: DecodeJob| (job.work.data)(Arc::new(AtomicBool::new(false)), Default::default());
        let probe = make(DecodeUrgency::Visible, limits);
        assert!(probe.work.bytes.input < limits.input);
        let Err(DecodeFailure::Credit { bytes: credit, .. }) = run(probe) else {
            panic!("the signature probe must request staging before opening JPEG");
        };
        assert!(credit.input >= encoded.next_power_of_two() + (4 << 20));
        assert!(credit.input > limits.input);

        let job = make(DecodeUrgency::Retry(credit), limits);
        let mut scheduler: Scheduler<_, _, DecodeOutput> = Scheduler::new(limits);
        let id = Subscriber { owner: 1, epoch: 0 };
        scheduler.advance(id);
        let demand = Demand {
            group: Group::VisiblePreview,
            deadline: Duration::ZERO,
            earliest: Duration::ZERO,
            after: vec![],
            distance: 0,
        };
        assert!(matches!(
            scheduler.subscribe(id, job.key, demand, job.work),
            Subscription::TooLarge
        ));
        assert!(scheduler.dispatch(Duration::ZERO).is_none());
        assert_eq!(scheduler.charged_bytes(), 0);

        let limits = Limits::default();
        let job = make(DecodeUrgency::Retry(credit), limits);
        assert!(job.work.bytes.input <= limits.input);
        let output = run(job).unwrap();
        assert_eq!(output.display_size, (1.0, 1.0));
    }

    #[test]
    fn large_png_uses_its_streaming_input_credit() {
        use image::{
            ImageEncoder as _,
            codecs::png::{CompressionType, FilterType, PngEncoder},
        };

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("page.png");
        let file = std::fs::File::create(&path).unwrap();
        let (width, height) = (2048u32, 2048u32);
        let pixels = vec![42; usize::try_from(width * height * 3).unwrap()];
        PngEncoder::new_with_quality(file, CompressionType::Uncompressed, FilterType::NoFilter)
            .write_image(&pixels, width, height, image::ExtendedColorType::Rgb8)
            .unwrap();
        let book = scheduled_book(&path);
        let limits = Limits::default();
        let job = book
            .job(0, Quality::Preview, None, DecodeUrgency::Visible, limits)
            .unwrap();
        let encoded = std::fs::metadata(path).unwrap().len();
        assert!(
            codec_input_credit(
                lt_image::ImageProvider::ID,
                &[0xff, 0xd8, 0xff],
                encoded,
                false
            ) > limits.input
        );
        assert!(job.work.bytes.input <= limits.input);
        let output = (job.work.data)(Arc::new(AtomicBool::new(false)), Default::default()).unwrap();
        assert_eq!(output.display_size, (2048.0, 2048.0));
    }

    #[test]
    fn large_bmp_retries_scratch_without_jpeg_metadata_credit() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("page.bmp");
        let mut file = std::fs::File::create(&path).unwrap();
        let (width, height) = (2048u32, 2048u32);
        let pixels = vec![42; usize::try_from(width * height * 3).unwrap()];
        image::codecs::bmp::BmpEncoder::new(&mut file)
            .encode(&pixels, width, height, image::ExtendedColorType::Rgb8)
            .unwrap();
        drop(file);
        let book = scheduled_book(&path);
        let limits = Limits::default();
        let job = |urgency| {
            book.job(0, Quality::Preview, None, urgency, limits)
                .unwrap()
        };
        let run =
            |job: DecodeJob| (job.work.data)(Arc::new(AtomicBool::new(false)), Default::default());
        let first = job(DecodeUrgency::Visible);
        let input = first.work.bytes.input;
        let Err(DecodeFailure::Credit { bytes: credit, .. }) = run(first) else {
            panic!("BMP needs more pixel scratch");
        };
        assert_eq!(credit.input, input);
        assert!(credit.scratch.is_some());
        let retry = job(DecodeUrgency::Retry(credit));
        assert!(retry.work.bytes.input <= limits.input);
        assert_eq!(run(retry).unwrap().display_size, (2048.0, 2048.0));
    }

    #[test]
    fn a_6_mp_comic_page_refines_to_full_resolution_under_low_memory() {
        use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};
        use lt_sched::still::{Demand, Group, Scheduler, Subscriber, Subscription};
        use std::time::Duration;

        let (width, height) = (1988_u32, 3056_u32);
        let pixels: Vec<u8> = (0..height)
            .flat_map(|y| {
                (0..width).flat_map(move |x| [x, y, x ^ y].map(|v| v.to_le_bytes()[0] | 7))
            })
            .collect();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
            .encode(&pixels, width, height, image::ExtendedColorType::Rgb8)
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("manga.cbz");
        let mut zip = ZipBuilder::new(std::fs::File::create(&path).unwrap());
        zip.add(MemberSpec::stored(b"001.jpg"), &jpeg).unwrap();
        zip.finish(b"", Zip64::Auto).unwrap();

        let book = scheduled_book(&path);
        let limits = Limits::low_memory();
        let run =
            |job: &DecodeJob| (job.work.data)(Arc::new(AtomicBool::new(false)), Default::default());
        // Learn the preview's input and scratch credit the way the reader does.
        let mut urgency = DecodeUrgency::Visible;
        let preview = loop {
            let job = book
                .job(0, Quality::Preview, None, urgency, limits)
                .unwrap();
            match run(&job) {
                Err(DecodeFailure::Credit { bytes, .. }) => urgency = DecodeUrgency::Retry(bytes),
                _ => break job,
            }
        };

        let mut scheduler: Scheduler<_, _, DecodeOutput> = Scheduler::new(limits);
        let reader = Subscriber { owner: 1, epoch: 0 };
        scheduler.advance(reader);
        let demand = |group| Demand {
            group,
            deadline: Duration::ZERO,
            earliest: Duration::ZERO,
            after: vec![],
            distance: 0,
        };
        let subscription = scheduler.subscribe(
            reader,
            preview.key,
            demand(Group::VisiblePreview),
            preview.work,
        );
        assert!(matches!(subscription, Subscription::Waiting));
        let work = scheduler.dispatch(Duration::ZERO).unwrap();
        let Ok(output) = (work.data)(Arc::new(AtomicBool::new(false)), Default::default()) else {
            panic!("the preview decodes");
        };
        let hint = output.detail.expect("a scaled preview offers detail");
        let bytes = output.bytes;
        scheduler
            .complete(work.attempt, Duration::ZERO, Some((output, bytes)))
            .unwrap();

        // The provider's 46.35 MiB full-frame workspace plus 2 MiB staging
        // once exceeded the 48 MiB scratch share and was refused as too large.
        let detail = book
            .job(
                0,
                Quality::Detail,
                Some(hint),
                DecodeUrgency::Visible,
                limits,
            )
            .unwrap();
        let scratch = detail.work.bytes.scratch;
        let subscription = scheduler.subscribe(
            reader,
            detail.key,
            demand(Group::VisibleRefinement),
            detail.work,
        );
        assert!(matches!(subscription, Subscription::Waiting));
        assert!(scratch < 22 * MIB);
        let work = scheduler.dispatch(Duration::ZERO).unwrap();
        // The resident preview and the detail reservation together stay
        // within the decode share of the 192 MiB host profile.
        assert!(scheduler.charged_bytes() <= limits.bytes);
        assert!(limits.bytes < 192 * MIB);
        let Ok(output) = (work.data)(Arc::new(AtomicBool::new(false)), Default::default()) else {
            panic!("the detail decodes");
        };
        let pyramid = output.page.sprites.pyramid();
        assert_eq!((pyramid.width(), pyramid.height()), (width, height));
        assert_eq!(output.display_size, (f64::from(width), f64::from(height)));
        assert!(output.detail.is_none());
    }

    #[test]
    fn jpeg_input_retry_can_fit_low_memory_prefetch() {
        use image::ImageEncoder as _;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("profile.jpg");
        let mut encoder =
            image::codecs::jpeg::JpegEncoder::new(std::fs::File::create(&path).unwrap());
        encoder.set_icc_profile(vec![42; 2 << 20]).unwrap();
        encoder
            .encode(&[88], 1, 1, image::ExtendedColorType::L8)
            .unwrap();
        let book = scheduled_book(&path);
        let limits = Limits::low_memory();
        let job = |urgency| {
            book.job(0, Quality::Preview, None, urgency, limits)
                .unwrap()
        };
        let run =
            |job: DecodeJob| (job.work.data)(Arc::new(AtomicBool::new(false)), Default::default());
        let Err(DecodeFailure::Credit { bytes: credit, .. }) = run(job(DecodeUrgency::Prefetch))
        else {
            panic!("JPEG needs more input credit");
        };
        assert!(credit.scratch.is_none());
        let retry = job(DecodeUrgency::PrefetchRetry(credit));
        assert!(retry.work.bytes.total().unwrap() <= limits.prefetch);
        assert_eq!(run(retry).unwrap().display_size, (1.0, 1.0));
    }

    #[test]
    fn two_wide_jpegs_share_the_prefetch_allowance_after_retry() {
        use lt_sched::still::{Demand, Group, Scheduler, Subscriber, Subscription};
        use std::time::Duration;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("first.jpg");
        let (width, height) = (2049_u32, 2048_u32);
        let file = std::fs::File::create(&path).unwrap();
        let pixels = vec![127; usize::try_from(width * height).unwrap()];
        image::codecs::jpeg::JpegEncoder::new(file)
            .encode(&pixels, width, height, image::ExtendedColorType::L8)
            .unwrap();
        std::fs::copy(&path, temp.path().join("second.jpg")).unwrap();
        let book = scheduled_book(temp.path());
        let limits = Limits::default();
        let mut scheduler = Scheduler::new(limits);
        let subscriber = Subscriber { owner: 0, epoch: 0 };
        scheduler.advance(subscriber);
        let demand = |group| Demand {
            group,
            deadline: Duration::ZERO,
            earliest: Duration::ZERO,
            after: vec![],
            distance: 1,
        };
        let mut jobs = Vec::new();
        for index in 0..2 {
            let job = book
                .job(
                    index,
                    Quality::Preview,
                    None,
                    DecodeUrgency::Prefetch,
                    limits,
                )
                .unwrap();
            assert_eq!(job.work.bytes.input, lt_format_api::MAX_PROBE_HEAD as u64);
            jobs.push(job.key.clone());
            scheduler.subscribe(subscriber, job.key, demand(Group::Imminent), job.work);
        }

        let mut attempts = [0; 2];
        while let Some(attempt) = scheduler.dispatch(Duration::ZERO) {
            let index = jobs.iter().position(|key| *key == attempt.key).unwrap();
            attempts[index] += 1;
            assert!(attempts[index] <= 3);
            match (attempt.data)(attempt.cancelled, Default::default()) {
                Ok(output) => {
                    let pyramid = output.page.sprites.pyramid();
                    assert_eq!((pyramid.width(), pyramid.height()), (1024, 1024));
                    assert_eq!(output.display_size, (f64::from(width), f64::from(height)));
                    assert!(output.detail.unwrap().input > 0);
                    let bytes = output.bytes + TileGrid::DEFAULT.sprite_bytes();
                    assert!(
                        scheduler
                            .complete(attempt.attempt, Duration::ZERO, Some((output, bytes)))
                            .unwrap()
                            .value
                            .is_some()
                    );
                }
                Err(DecodeFailure::Credit { bytes, .. }) => {
                    scheduler
                        .complete(attempt.attempt, Duration::ZERO, None)
                        .unwrap();
                    let job = book
                        .job(
                            index,
                            Quality::Preview,
                            None,
                            DecodeUrgency::PrefetchRetry(bytes),
                            limits,
                        )
                        .unwrap();
                    assert!(job.work.bytes.total().unwrap() < limits.prefetch / 2);
                    scheduler.subscribe(subscriber, job.key, demand(Group::Imminent), job.work);
                }
                Err(error) => panic!("{error:?}"),
            }
        }
        assert_eq!(attempts, [2, 2]);
        for index in 0..2 {
            let job = book
                .job(
                    index,
                    Quality::Preview,
                    None,
                    DecodeUrgency::Visible,
                    limits,
                )
                .unwrap();
            assert!(matches!(
                scheduler.subscribe(subscriber, job.key, demand(Group::VisiblePreview), job.work),
                Subscription::Resident(_)
            ));
        }
    }

    #[test]
    fn png_detail_uses_the_preview_measurements_and_the_configured_source_size() {
        use image::ImageEncoder as _;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("page.png");
        let width = 1600;
        let height = 800;
        image::codecs::png::PngEncoder::new(std::fs::File::create(&path).unwrap())
            .write_image(
                &vec![42; 1600 * 800],
                width,
                height,
                image::ExtendedColorType::L8,
            )
            .unwrap();
        let mut book = scheduled_book(&path);
        book.policy.maximum_source_size =
            Some((1200.try_into().unwrap(), 1200.try_into().unwrap()));
        book.provider = still_version(&book.policy);
        let limits = Limits::default();
        let job = |quality, hint| {
            book.job(0, quality, hint, DecodeUrgency::Visible, limits)
                .unwrap()
        };
        let preview = job(Quality::Preview, None);
        let run = |job: &DecodeJob| {
            (job.work.data)(Arc::new(AtomicBool::new(false)), Default::default()).unwrap()
        };
        let frame = run(&preview);
        assert_eq!(frame.display_size, (1200.0, 600.0));
        let pyramid = frame.page.sprites.pyramid();
        assert_eq!((pyramid.width(), pyramid.height()), (1024, 512));
        let hint = frame.detail.unwrap();
        assert_eq!(hint.oriented_size, (1200, 600));
        assert_eq!(hint.frame_bytes, 1600 * 800 * 4);
        assert_eq!(hint.input, preview.work.bytes.input);
        let detail = job(Quality::Detail, Some(hint));
        assert_eq!(detail.key.source, preview.key.source);
        assert_ne!(detail.key, preview.key);
        assert_eq!(detail.work.bytes.input, hint.input);
        assert_eq!(detail.work.bytes.scratch, hint.scratch + STAGING_BYTES);
        assert_eq!(detail.work.bytes.output, hint.peak_output);
        let frame = run(&detail);
        let pyramid = frame.page.sprites.pyramid();
        assert_eq!((pyramid.width(), pyramid.height()), (1200, 600));
        assert!(frame.detail.is_none());
    }

    /// A 16-bit RGB PNG of one sample, 0x00ff: rounding gives 1 of 255 where
    /// keeping the high byte gives 0 and the wrong byte order 254.
    pub(super) fn deep_png(path: &Path, width: u32, height: u32) {
        use image::ImageEncoder as _;

        let samples = width as usize * height as usize * 3;
        // The encoder takes 16-bit samples in native byte order.
        image::codecs::png::PngEncoder::new(std::fs::File::create(path).unwrap())
            .write_image(
                &0x00ff_u16.to_ne_bytes().repeat(samples),
                width,
                height,
                image::ExtendedColorType::Rgb16,
            )
            .unwrap();
    }

    /// A solid PNG tagged Display P3 by a cICP chunk, so the reader takes it
    /// through linear light.
    fn tagged_png(path: &Path, width: u32, height: u32, pixel: &[u8]) {
        use image::ImageEncoder as _;

        let color = if pixel.len() == 8 {
            image::ExtendedColorType::Rgba16
        } else {
            image::ExtendedColorType::Rgba8
        };
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(
                &pixel.repeat(width as usize * height as usize),
                width,
                height,
                color,
            )
            .unwrap();
        // The cICP chunk goes between the IHDR and the image data.
        bytes.splice(33..33, *b"\0\0\0\x04cICP\x0c\x0d\0\x01\x6e\x03\xe3\xef");
        std::fs::write(path, bytes).unwrap();
    }

    fn display_p3() -> ColorPipeline {
        ColorPipeline::sdr_srgb(ColorMetadata {
            info: lt_format_api::ColorInfo {
                cicp: Some(lt_format_api::Cicp {
                    primaries: 12,
                    transfer: 13,
                    matrix: 0,
                    full_range: true,
                }),
                ..lt_format_api::ColorInfo::default()
            },
            alpha: lt_format_api::AlphaMode::Straight,
            icc_profile: None,
        })
    }

    #[test]
    fn a_tagged_12_megapixel_still_reserves_its_conversion_and_opens_on_default_limits() {
        use lt_core::pyramid::TileKey;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("page.png");
        let pixel = [200, 120, 60, 255];
        tagged_png(&path, 4000, 3000, &pixel);
        let book = scheduled_book(&path);
        let limits = Limits::default();
        let job = |quality, hint, urgency| book.job(0, quality, hint, urgency, limits);
        let run = |job: DecodeJob| {
            (job.work.data)(Arc::new(AtomicBool::new(false)), Default::default()).unwrap()
        };
        let hint = run(job(Quality::Preview, None, DecodeUrgency::Visible).unwrap())
            .detail
            .unwrap();

        // The detail reserves the frame and what converting it holds beside
        // it: the pyramid, one chunk and a few rows of linear light, not the
        // 48 bytes a pixel a whole-frame conversion took.
        let frame = 4000 * 3000 * 4;
        let pipeline = display_p3();
        assert!(!pipeline.is_srgb_passthrough(lt_format_api::PixelFormat::Rgba8));
        let workspace =
            pipeline.level_sprites_workspace(4000, 3000, lt_format_api::PixelFormat::Rgba8, 0);
        assert!(workspace > lt_core::pyramid::TileGrid::DEFAULT.sprite_bytes());
        assert!(workspace < frame / 2, "{workspace}");
        assert_eq!(hint.peak_output, frame + workspace);

        // It opens as visible detail, and its prefetch is admitted too.
        let prefetch = job(Quality::Detail, Some(hint), DecodeUrgency::Prefetch).unwrap();
        assert_eq!(prefetch.work.bytes.output, hint.peak_output);
        assert!(limits.admits(prefetch.work.bytes, prefetch.work.cpu, Group::Imminent));
        let visible = job(Quality::Detail, Some(hint), DecodeUrgency::Visible).unwrap();
        assert_eq!(visible.work.bytes.output, hint.peak_output);
        assert!(admitted(&visible, limits));
        let detail = run(visible);
        let pyramid = detail.page.sprites.pyramid();
        assert_eq!((pyramid.width(), pyramid.height()), (4000, 3000));
        let sprite = detail.page.sprites.sprite(TileKey {
            level: 0,
            col: 0,
            row: 0,
        });
        let expected = pipeline
            .convert_to_oriented_bgra(1, 1, lt_format_api::PixelFormat::Rgba8, pixel.to_vec(), 0)
            .unwrap();
        assert_eq!(&sprite.as_bytes()[..4], expected.as_bytes());
        assert_ne!(&sprite.as_bytes()[..4], &[60, 120, 200, 255]);
    }

    #[test]
    fn a_preview_whose_conversion_outgrows_its_lease_asks_for_more_scratch() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("page.png");
        // 1024x1024 Rgba16 fills the preview frame, and its pyramid and the
        // conversion's chunk take more than 2 MiB of scratch beside it.
        tagged_png(&path, 1024, 1024, &[0, 200, 0, 120, 0, 60, 255, 255]);
        let mut book = open(
            &path,
            &OpenOptions::default(),
            stills(StillPolicy::default()),
        )
        .unwrap();
        let request = book.order().request(0).unwrap();
        let decode = |book: &mut Book| book.decode_request(request).unwrap();
        let workspace =
            display_p3().level_sprites_workspace(1024, 1024, lt_format_api::PixelFormat::Rgba16, 0);
        let needed = 1024 * 1024 * 8 + workspace;
        assert!(needed > PREVIEW_OUTPUT + STAGING_BYTES);

        // As a speculative preview leases it when little credit is left.
        let lease = Bytes {
            input: MIB,
            scratch: STAGING_BYTES,
            output: PREVIEW_OUTPUT,
        };
        let failure = display_page(
            decode(&mut book),
            "page.png".into(),
            DecodeQuality::Preview,
            lease,
            None,
        )
        .err()
        .unwrap();
        let DecodeFailure::Credit { bytes, error } = failure else {
            panic!("expected a credit, got {failure:?}");
        };
        let shortfall = needed - PREVIEW_OUTPUT - STAGING_BYTES;
        let beyond = format!("{} MiB beyond its decode lease", shortfall.div_ceil(MIB));
        assert!(error.contains(&beyond), "{error}");
        assert_eq!(bytes.input, MIB);
        assert_eq!(bytes.scratch, Some(needed - PREVIEW_OUTPUT));

        // The retry's lease is enough.
        let lease = Bytes {
            scratch: bytes.scratch.unwrap(),
            ..lease
        };
        let page = display_page(
            decode(&mut book),
            "page.png".into(),
            DecodeQuality::Preview,
            lease,
            None,
        )
        .unwrap()
        .page;
        let pyramid = page.sprites.pyramid();
        assert_eq!((pyramid.width(), pyramid.height()), (1024, 1024));
    }

    #[test]
    fn a_16_bit_png_previews_and_details_within_its_rgba16_frame_limit() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("page.png");
        deep_png(&path, 2048, 1536);
        let book = scheduled_book(&path);
        let limits = Limits::default();
        let job = |quality, hint| book.job(0, quality, hint, DecodeUrgency::Visible, limits);
        let run = |job: &DecodeJob| {
            (job.work.data)(Arc::new(AtomicBool::new(false)), Default::default()).unwrap()
        };
        let preview = job(Quality::Preview, None).unwrap();
        assert!(preview.work.bytes.output >= 1024 * 768 * 8);
        let frame = run(&preview);
        let pyramid = frame.page.sprites.pyramid();
        assert_eq!((pyramid.width(), pyramid.height()), (1024, 768));
        let hint = frame.detail.unwrap();
        assert_eq!(hint.frame_bytes, 2048 * 1536 * 8);
        assert_eq!(
            hint.frame_limit,
            frame_limit(lt_format_api::PixelFormat::Rgba16)
        );
        // Unfitted, the frame narrows in place: nothing else outweighs it.
        assert_eq!(hint.peak_output, hint.frame_bytes);
        let refused = job(
            Quality::Detail,
            Some(DetailHint {
                frame_limit: hint.frame_bytes - 1,
                ..hint
            }),
        );
        assert!(
            matches!(&refused, Err(message) if message.starts_with("Full-resolution decode exceeds")),
            "{:?}",
            refused.err()
        );
        let frame = run(&job(Quality::Detail, Some(hint)).unwrap());
        let pyramid = frame.page.sprites.pyramid();
        assert_eq!((pyramid.width(), pyramid.height()), (2048, 1536));
        assert!(frame.detail.is_none());
    }

    #[test]
    fn a_fitted_16_bit_detail_reserves_its_resize_at_full_depth() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("page.png");
        deep_png(&path, 2048, 1536);
        let mut book = scheduled_book(&path);
        book.policy.maximum_source_size =
            Some((1200.try_into().unwrap(), 1200.try_into().unwrap()));
        book.provider = still_version(&book.policy);
        let preview = book
            .job(
                0,
                Quality::Preview,
                None,
                DecodeUrgency::Visible,
                Limits::default(),
            )
            .unwrap();
        let output =
            (preview.work.data)(Arc::new(AtomicBool::new(false)), Default::default()).unwrap();
        let hint = output.detail.unwrap();
        assert_eq!(hint.oriented_size, (1200, 900));
        assert_eq!(hint.peak_output, hint.frame_bytes + 1200 * 900 * 8);
    }

    /// Whether the scheduler takes `job` as visible detail under `limits`,
    /// where it would otherwise fail the page as over the decode budget.
    fn admitted(job: &DecodeJob, limits: Limits) -> bool {
        limits.admits(job.work.bytes, job.work.cpu, Group::VisibleRefinement)
    }

    #[test]
    fn a_16_bit_png_too_deep_for_its_reserve_details_as_rgba8() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("page.png");
        // 14.7 Mpx: 112 MiB as Rgba16, past the low-memory 96 MiB decoded
        // cache and, with its scratch, the default 112 MiB prefetch credit.
        deep_png(&path, 4096, 3584);
        let book = scheduled_book(&path);
        let job = |quality, hint, urgency, limits| book.job(0, quality, hint, urgency, limits);
        let run = |job: DecodeJob| {
            (job.work.data)(Arc::new(AtomicBool::new(false)), Default::default()).unwrap()
        };
        let low = Limits::low_memory();
        let preview = job(Quality::Preview, None, DecodeUrgency::Visible, low).unwrap();
        let hint = run(preview).detail.unwrap();
        assert_eq!(hint.frame_bytes, 4096 * 3584 * 8);
        assert!(hint.peak_output > low.decoded);
        let narrowed = hint.narrowed.expect("an Rgba16 page can narrow");
        assert_eq!(narrowed.frame_bytes, 4096 * 3584 * 4);

        // On the low-memory profile the visible detail narrows.
        let detail = job(Quality::Detail, Some(hint), DecodeUrgency::Visible, low).unwrap();
        assert_eq!(detail.work.bytes.output, narrowed.peak_output);
        assert!(admitted(&detail, low));
        let frame = run(detail);
        let pyramid = frame.page.sprites.pyramid();
        assert_eq!((pyramid.width(), pyramid.height()), (4096, 3584));
        assert!(frame.detail.is_none());
        let sprite = frame.page.sprites.sprite(lt_core::pyramid::TileKey {
            level: 0,
            col: 0,
            row: 0,
        });
        // 0x00ff of 0xffff rounds to 1 of 255 in the narrowed frame too.
        assert_eq!(&sprite.as_bytes()[..4], &[1, 1, 1, 255]);

        // By default the visible detail keeps its depth, and its prefetch,
        // held to the prefetch credit, narrows instead of being refused.
        let limits = Limits::default();
        let visible = job(Quality::Detail, Some(hint), DecodeUrgency::Visible, limits).unwrap();
        assert_eq!(visible.work.bytes.output, hint.peak_output);
        let prefetch = job(Quality::Detail, Some(hint), DecodeUrgency::Prefetch, limits).unwrap();
        assert_eq!(prefetch.work.bytes.output, narrowed.peak_output);
        assert!(limits.admits(prefetch.work.bytes, prefetch.work.cpu, Group::Imminent));
        let deep = Bytes {
            output: hint.peak_output,
            ..prefetch.work.bytes
        };
        assert!(!limits.admits(deep, prefetch.work.cpu, Group::Imminent));
    }

    #[test]
    fn a_16_bit_tiled_tiff_too_deep_for_its_reserve_details_as_rgba8() {
        use std::io::Write as _;

        // 14.7 Mpx of raw 16-bit RGB tiles: 112 MiB as Rgba16, past the
        // low-memory 96 MiB decoded cache. Its directory and first rows
        // are resident; the rest reads as zeros.
        let fixture = tiled_fixture::GeneratedTiff::with_depth(4096, 3584, 512, 1, false, true);
        let file = tempfile::Builder::new().suffix(".tiff").tempfile().unwrap();
        let mut prefix = vec![0; 64 << 10];
        fixture.read(0, &mut prefix);
        file.as_file().write_all(&prefix).unwrap();
        file.as_file().set_len(fixture.len()).unwrap();
        let book = scheduled_book(file.path());
        let job = |quality, hint, urgency, limits| book.job(0, quality, hint, urgency, limits);
        let run =
            |job: DecodeJob| (job.work.data)(Arc::new(AtomicBool::new(false)), Default::default());
        let low = Limits::low_memory();
        // The TIFF directory is funded on a retry.
        let preview = job(Quality::Preview, None, DecodeUrgency::Visible, low).unwrap();
        let output = match run(preview) {
            Err(DecodeFailure::Credit { bytes, .. }) => {
                run(job(Quality::Preview, None, DecodeUrgency::Retry(bytes), low).unwrap())
            }
            output => output,
        };
        let hint = output.unwrap().detail.unwrap();
        assert_eq!(hint.frame_bytes, 4096 * 3584 * 8);
        assert!(hint.peak_output > low.decoded);
        // Tiles reach the sink a band at a time, so the scratch fits.
        assert!(hint.scratch < 17 * MIB);
        let narrowed = hint.narrowed.expect("an Rgba16 page can narrow");

        let detail = job(Quality::Detail, Some(hint), DecodeUrgency::Visible, low).unwrap();
        assert_eq!(detail.work.bytes.output, narrowed.peak_output);
        assert!(admitted(&detail, low));
        let frame = run(detail).unwrap();
        let pyramid = frame.page.sprites.pyramid();
        assert_eq!((pyramid.width(), pyramid.height()), (4096, 3584));
        let sprite = frame.page.sprites.sprite(lt_core::pyramid::TileKey {
            level: 0,
            col: 0,
            row: 0,
        });
        // Pixel (3, 0), behind the sprite's 1-pixel gutter, is 777, 10 and
        // 779 of 65535, which round to 3, 0 and 3.
        assert_eq!(tiled_fixture::level_at(3, 0), [777, 10, 779]);
        assert_eq!(&sprite.as_bytes()[16..20], &[3, 0, 3, 255]);

        // By default the visible detail keeps its depth.
        let limits = Limits::default();
        let visible = job(Quality::Detail, Some(hint), DecodeUrgency::Visible, limits).unwrap();
        assert_eq!(visible.work.bytes.output, hint.peak_output);
    }

    #[test]
    fn a_16_bit_png_that_fits_the_low_memory_cache_details_at_full_depth() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("page.png");
        deep_png(&path, 2048, 1536);
        let book = scheduled_book(&path);
        let limits = Limits::low_memory();
        let job = |quality, hint| book.job(0, quality, hint, DecodeUrgency::Visible, limits);
        let preview = job(Quality::Preview, None).unwrap();
        let hint = (preview.work.data)(Arc::new(AtomicBool::new(false)), Default::default())
            .unwrap()
            .detail
            .unwrap();
        assert!(hint.narrowed.is_some());
        let detail = job(Quality::Detail, Some(hint)).unwrap();
        assert_eq!(detail.work.bytes.output, hint.peak_output);
        assert!(admitted(&detail, limits));
    }

    #[test]
    fn an_8_bit_page_has_no_narrowed_detail() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("page.png");
        image::RgbaImage::from_pixel(2048, 1536, image::Rgba([1, 2, 3, 255]))
            .save(&path)
            .unwrap();
        let book = scheduled_book(&path);
        let preview = book
            .job(
                0,
                Quality::Preview,
                None,
                DecodeUrgency::Visible,
                Limits::default(),
            )
            .unwrap();
        let hint = (preview.work.data)(Arc::new(AtomicBool::new(false)), Default::default())
            .unwrap()
            .detail
            .unwrap();
        assert!(hint.narrowed.is_none());
    }

    #[test]
    fn a_deep_detail_narrows_only_where_its_own_reserve_is_refused() {
        let pixels = 4096 * 3584;
        let hint = DetailHint {
            input: MIB,
            oriented_size: (4096, 3584),
            frame_bytes: pixels * 8,
            frame_limit: frame_limit(lt_format_api::PixelFormat::Rgba16),
            peak_output: pixels * 8,
            scratch: MIB,
            narrowed: Some(NarrowedDetail {
                frame_bytes: pixels * 4,
                peak_output: pixels * 16 / 3,
            }),
        };
        let limits = Limits::default();
        let reserve = |urgency| detail_reserve(&hint, MIB, urgency, limits);
        // Visible detail has the decoded cache; 112 MiB of Rgba16 fits it.
        let visible = reserve(DecodeUrgency::Visible);
        assert!(!visible.narrow);
        assert_eq!(
            (visible.frame, visible.output),
            (hint.frame_bytes, hint.peak_output)
        );
        // Speculation has only the prefetch credit, which the 8-bit frame fits.
        for urgency in [
            DecodeUrgency::Prefetch,
            DecodeUrgency::PrefetchRetry(DecodeCredit {
                input: MIB,
                scratch: None,
            }),
        ] {
            let prefetch = reserve(urgency);
            assert!(prefetch.narrow);
            assert_eq!(
                (prefetch.frame, prefetch.output),
                (pixels * 4, pixels * 16 / 3)
            );
        }
        // An 8-bit page has nothing to narrow to.
        let shallow = DetailHint {
            narrowed: None,
            ..hint
        };
        assert!(!detail_reserve(&shallow, MIB, DecodeUrgency::Prefetch, limits).narrow);
        // Nor does a page whose scratch alone passes the prefetch credit:
        // narrowing would not admit it, and its carried detail would lose
        // depth the visible detail has room for.
        let busy = DetailHint {
            scratch: limits.prefetch,
            ..hint
        };
        assert!(!detail_reserve(&busy, MIB, DecodeUrgency::Prefetch, limits).narrow);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn the_reader_registers_svg_as_a_worker() {
        let mut registry = stills(StillPolicy::default());
        let registration = registry.provider_mut(lt_image::SvgProvider::ID).unwrap();
        assert_eq!(registration.executor, Executor::Worker);
    }

    #[test]
    fn an_svg_page_is_charged_its_open_credit_and_renders_at_its_size() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("page.svg");
        let mut page = br#"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="300"><rect width="300" height="300" fill="red"/></svg>"#.to_vec();
        page.resize(896 << 10, b' ');
        std::fs::write(&path, page).unwrap();
        let encoded = std::fs::metadata(&path).unwrap().len();
        let credit = codec_input_credit(lt_image::SvgProvider::ID, b"<svg", encoded, false);
        let probe = u64::try_from(lt_format_api::MAX_PROBE_HEAD).unwrap();
        let open_credit = lt_image::SvgProvider::input_credit(encoded);
        #[cfg(target_os = "linux")]
        let open_credit = encoded + open_credit.max(u64::from(lt_format_api::MAX_READ_BYTES));
        assert_eq!(credit, probe + open_credit);
        let limits = Limits::low_memory();
        assert!(credit <= limits.input);
        let book = scheduled_book(&path);
        assert!(book.provider.contains(lt_image::SvgProvider::ID));
        let make = |urgency| {
            book.job(0, Quality::Preview, None, urgency, limits)
                .unwrap()
        };
        let run =
            |job: DecodeJob| (job.work.data)(Arc::new(AtomicBool::new(false)), Default::default());
        let Err(DecodeFailure::Credit {
            bytes: page_credit, ..
        }) = run(make(DecodeUrgency::Visible))
        else {
            panic!("an unfunded SVG was opened");
        };
        assert_eq!(page_credit.input, credit);
        let output = run(make(DecodeUrgency::Retry(page_credit))).unwrap();
        assert_eq!(output.display_size, (300.0, 300.0));
        #[cfg(target_os = "linux")]
        {
            // A 64 MiB zoom can use the low-memory profile's 48 MiB scratch
            // pool because the worker publishes one bounded chunk at a time.
            let vector = output.page.vector.unwrap();
            let edge = 4096;
            let zoom = vector
                .job(
                    edge,
                    Some(DecodeCredit {
                        scratch: Some(STAGING_BYTES),
                        ..page_credit
                    }),
                    limits,
                )
                .unwrap();
            let Err(DecodeFailure::Credit {
                bytes: zoom_credit, ..
            }) = run(zoom)
            else {
                panic!("zoom rendered without credit for the shared pixels");
            };
            assert!(
                zoom_credit.scratch.unwrap() > lt_image::MAX_SVG_TRANSFER_BYTES + STAGING_BYTES
            );
            let zoom = vector.job(edge, Some(zoom_credit), limits).unwrap();
            assert!(zoom.work.bytes.scratch <= limits.scratch);
            assert!(zoom.work.bytes.output <= limits.decoded);
            assert!(
                zoom.work.bytes.input + zoom.work.bytes.scratch + zoom.work.bytes.output
                    <= limits.bytes
            );
            let zoomed = run(zoom).unwrap();
            let pyramid = zoomed.page.sprites.pyramid();
            assert_eq!((pyramid.width(), pyramid.height()), (edge, edge));
        }
    }

    #[test]
    fn svg_zoom_admission_uses_native_dimensions_under_the_source_size_policy() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("page.svg");
        std::fs::write(
            &path,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="3840" height="1946"><rect width="3840" height="1946" fill="red"/></svg>"#,
        )
        .unwrap();
        let mut book = scheduled_book(&path);
        book.policy.maximum_source_size = Some((800.try_into().unwrap(), 800.try_into().unwrap()));
        let limits = Limits::default();
        let preview = book
            .job(0, Quality::Preview, None, DecodeUrgency::Visible, limits)
            .unwrap();
        let run =
            |job: &DecodeJob| (job.work.data)(Arc::new(AtomicBool::new(false)), Default::default());
        let Err(DecodeFailure::Credit { bytes, .. }) = run(&preview) else {
            panic!("the SVG preview must request its provider input");
        };
        let preview = book
            .job(
                0,
                Quality::Preview,
                None,
                DecodeUrgency::Retry(bytes),
                limits,
            )
            .unwrap();
        let preview = run(&preview).unwrap();
        let vector = preview.page.vector.unwrap();
        assert_eq!(vector.intrinsic_size(), (800, 405));
        assert_eq!(vector.raster_size(), (3840, 1946));

        let edge = 2304;
        let render = vector.job(edge, Some(bytes), limits).unwrap();
        let frame = run(&render).unwrap();
        let pyramid = frame.page.sprites.pyramid();
        assert_eq!((pyramid.width(), pyramid.height()), (2304, 1168));
        assert!(frame.bytes + TileGrid::DEFAULT.sprite_bytes() <= render.work.bytes.output);
    }

    #[test]
    fn decode_command_line_options_select_the_shared_memory_profile() {
        let args = arguments()
            .try_get_matches_from([
                "lt-app",
                "comic.cbz",
                "--low-memory",
                "--decode-workers",
                "2",
                "--decode-cache-mib",
                "108",
                "--prefetch-mib",
                "0",
                "--hide-page-loading",
            ])
            .unwrap();
        let options = OpenOptions::from_args(&args);
        assert_eq!(
            options.decode,
            Limits {
                bytes: 168 * MIB,
                decoded: 108 * MIB,
                prefetch: 0,
                workers: 2,
                ..Limits::low_memory()
            }
        );
        assert!(!options.reader.show_loading);
        assert_eq!(options.reader.atlas, AtlasLimits::LOW_MEMORY);

        let args = arguments()
            .try_get_matches_from(["lt-app", "comic.cbz", "--prefetch-mib", "10000"])
            .unwrap();
        let options = OpenOptions::from_args(&args);
        assert_eq!(options.decode.prefetch, options.decode.bytes);
        assert!(options.reader.show_loading);
        assert_eq!(options.reader.atlas, AtlasLimits::DEFAULT);
        for options in [["--decode-workers", "0"], ["--decode-cache-mib", "31"]] {
            assert!(
                arguments()
                    .try_get_matches_from(["lt-app", "comic.cbz"].into_iter().chain(options))
                    .is_err()
            );
        }
    }

    #[test]
    fn the_hidden_probe_flags_need_an_output_and_a_known_scenario() {
        let parse = |flags: &[&str]| {
            arguments().try_get_matches_from(
                ["lt-app", "comic.cbz"]
                    .into_iter()
                    .chain(flags.iter().copied()),
            )
        };
        let args = parse(&[
            "--probe",
            "pan:5",
            "--probe-out",
            "run.jsonl",
            "--probe-windows",
            "2",
        ])
        .unwrap();
        assert_eq!(
            args.get_one::<ReaderProbeConfig>("probe"),
            Some(&ReaderProbeConfig::parse("pan:5").unwrap())
        );
        assert_eq!(args.get_one::<u8>("probe-windows"), Some(&2));
        assert!(parse(&["--probe", "pan"]).is_err(), "no output to write");
        assert!(parse(&["--probe", "spin", "--probe-out", "x"]).is_err());
        assert!(parse(&["--probe-windows", "5"]).is_err());
    }

    #[test]
    fn the_application_opens_a_reader_window_on_the_test_platform() {
        let mut app = gpui_kit::TestApp::new();
        let window = app
            .update(|cx| open_window(fixture("sample.cbz"), ReaderLaunch::default(), cx))
            .unwrap();
        app.update(|cx| {
            window.read(cx).unwrap();
        });
    }

    #[test]
    fn the_profile_reader_opens_with_workspace_chrome() {
        let dir = tempfile::tempdir().unwrap();
        let environment = Environment {
            executable_directory: Some(dir.path().to_owned()),
            ..Environment::from_process()
        };
        let profile = Profile::resolve(ProfileMode::Portable, &environment).unwrap();
        let args = arguments().try_get_matches_from(["lt-app"]).unwrap();
        let launch = ReaderLaunch::from_args_with(&args, Some(&profile)).unwrap();
        let mut app = gpui_kit::TestApp::new();
        let window = app
            .update(|cx| open_window(fixture("sample.cbz"), launch, cx))
            .unwrap();
        app.update(|cx| {
            let window: gpui_kit::AnyWindowHandle = window.into();
            window
                .read::<gpui_kit::base::Root, _, _>(cx, |root, cx| {
                    assert!(
                        root.read(cx)
                            .view()
                            .clone()
                            .downcast::<lt_ui::dock::DockWindow>()
                            .is_ok()
                    );
                })
                .expect("the profile reader has a docking root");
        });
    }

    #[test]
    fn a_new_workspace_opens_at_the_size_of_a_standalone_reader() {
        let dir = tempfile::tempdir().unwrap();
        let profile = Profile::resolve(
            ProfileMode::Portable,
            &Environment {
                executable_directory: Some(dir.path().to_owned()),
                ..Environment::from_process()
            },
        )
        .unwrap();
        let args = arguments().try_get_matches_from(["lt-app"]).unwrap();
        let launch = ReaderLaunch::from_args_with(&args, Some(&profile)).unwrap();
        let mut app = gpui_kit::TestApp::new();
        app.update(|cx| {
            let docked = open_window(fixture("sample.cbz"), launch, cx).unwrap();
            assert!(docked.dock_host(cx).is_some());
            let standalone =
                open_window(fixture("sample.cbz"), ReaderLaunch::default(), cx).unwrap();
            assert!(standalone.direct().is_some());
            let extent = |reader: reader_window::ReaderWindow, cx: &mut gpui_kit::App| {
                gpui_kit::AnyWindowHandle::from(reader)
                    .update(cx, |_, window, _| window.bounds().size)
                    .unwrap()
            };
            let new = lt_layout::workspace::DEFAULT_WINDOW_SIZE;
            assert_eq!(extent(standalone, cx), size(px(new.width), px(new.height)));
            assert_eq!(extent(docked, cx), extent(standalone, cx));
        });
    }

    #[test]
    fn the_workspace_controls_slider_auto_hide_while_windowed() {
        use lt_command::{Argument, CommandId, ToggleMode};
        use lt_layout::Preset;

        let dir = tempfile::tempdir().unwrap();
        let profile = Profile::resolve(
            ProfileMode::Portable,
            &Environment {
                executable_directory: Some(dir.path().to_owned()),
                ..Environment::from_process()
            },
        )
        .unwrap();
        let args = arguments().try_get_matches_from(["lt-app"]).unwrap();
        let launch = ReaderLaunch::from_args_with(&args, Some(&profile)).unwrap();
        let mut app = gpui_kit::TestApp::new();
        app.update(|cx| {
            let window = open_window(fixture("sample.cbz"), launch, cx).unwrap();
            let host = window.dock_host(cx).unwrap().clone();
            let hide = || {
                CommandId::TogglePageSlider
                    .spec()
                    .invocation(Some(Argument::Toggle(ToggleMode::Off)))
                    .unwrap()
            };
            assert_eq!(host.read(cx).preset(), Preset::Reader);
            assert!(
                window
                    .update(cx, |reader, window, cx| {
                        assert!(!window.is_fullscreen());
                        assert!(reader.dispatch_page_slider(hide(), window, cx));
                        reader.window_state().slider_visible
                    })
                    .unwrap()
            );

            host.update(cx, |host, cx| {
                host.switch_workspace(Preset::NeeViewClassic, cx)
            });
            assert!(
                !window
                    .update(cx, |reader, window, cx| {
                        assert!(reader.dispatch_page_slider(hide(), window, cx));
                        reader.window_state().slider_visible
                    })
                    .unwrap()
            );
        });
    }

    #[test]
    fn an_unsaved_dock_edit_survives_application_quit() {
        use lt_layout::{BarId, Edge, LayoutStore, Preset, WindowState};
        let dir = tempfile::tempdir().unwrap();
        let profile = Profile::resolve(
            ProfileMode::Portable,
            &Environment {
                executable_directory: Some(dir.path().to_owned()),
                ..Environment::from_process()
            },
        )
        .unwrap();
        let args = arguments().try_get_matches_from(["lt-app"]).unwrap();
        let launch = ReaderLaunch::from_args_with(&args, Some(&profile)).unwrap();
        let store = LayoutStore::new(import::profile_target(&profile).layouts_dir());
        let app = gpui_kit::TestAppContext::single();
        let menu = BarId::new("menu").unwrap();
        let id = app.update(|cx| {
            let reader = open_window_for(Opening::empty(), launch, cx).unwrap();
            let host = reader.dock_host(cx).unwrap().clone();
            let id = host.read(cx).main_window().unwrap().clone();
            host.update(cx, |host, cx| host.move_bar(&id, &menu, Edge::Bottom, cx));
            cx.shutdown();
            id
        });
        let saved = store.load(Preset::Reader, WindowState::Normal, || {
            panic!("the quit hook must save the latest edit")
        });
        assert_eq!(
            saved.value.layout.reader(&id).unwrap().bars.edge_of(&menu),
            Some(Edge::Bottom)
        );
    }

    #[test]
    fn the_profile_workspace_survives_a_book_change_and_native_close() {
        use gpui_kit::{Focusable as _, TestAppContext, VisualTestContext};
        use lt_layout::{LayoutStore, PanelKind, Preset, WindowState};

        let dir = tempfile::tempdir().unwrap();
        let profile = Profile::resolve(
            ProfileMode::Portable,
            &Environment {
                executable_directory: Some(dir.path().to_owned()),
                ..Environment::from_process()
            },
        )
        .unwrap();
        let store = LayoutStore::new(import::profile_target(&profile).layouts_dir());
        store.set_active(Preset::NeeViewClassic).unwrap();
        let alternate = dir.path().join("second.cbz");
        std::fs::copy(fixture("sample.cbz"), &alternate).unwrap();
        let args = arguments().try_get_matches_from(["lt-app"]).unwrap();
        let launch = ReaderLaunch::from_args_with(&args, Some(&profile)).unwrap();
        let mut app = TestAppContext::single();
        let main = app.update(|cx| {
            launch.bind_open(cx);
            open_window(fixture("sample.cbz"), launch.clone(), cx).unwrap()
        });
        app.run_until_parked();
        let history = PanelKind::History.id();
        let (host, first, floating) = app.update(|cx| {
            let host = main.dock_host(cx).unwrap().clone();
            assert_eq!(host.read(cx).preset(), Preset::NeeViewClassic);
            let first = main.root(cx).unwrap().entity_id();
            let floating = host.update(cx, |host, cx| {
                host.detach_panel(&history, None, cx);
                let (id, _) = host.layout().locate(&history).unwrap();
                host.window_handle(id).unwrap()
            });
            (host, first, floating)
        });
        let second = app.update(|cx| {
            let reader = open_window(fixture("sample.cbz"), launch.clone(), cx).unwrap();
            assert!(reader.direct().is_some());
            reader
        });
        app.update_window(second.into(), |_, window, _| window.activate_window())
            .unwrap();
        app.run_until_parked();
        app.update_window(floating, |_, window, _| window.activate_window())
            .unwrap();
        app.run_until_parked();

        let request = OpenRequest::new(
            lt_platform::OpenSource::Shell,
            ActivationQueue::from_paths([alternate], Path::new("")),
            false,
        );
        app.update(|cx| {
            assert_eq!(cx.active_window(), Some(floating));
            let other_book = second.root(cx).unwrap().entity_id();
            launch
                .open_request(&request, routing::Target::Selected, cx)
                .unwrap();
            assert_ne!(main.root(cx).unwrap().entity_id(), first);
            assert_eq!(second.root(cx).unwrap().entity_id(), other_book);
            assert_eq!(main.dock_host(cx), Some(&host));
            assert!(cx.windows().contains(&floating));
            second
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        app.run_until_parked();
        for handle in [main.into(), floating] {
            app.update_window(handle, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        }

        // F6 leaves the floating panel for the replacement reader.
        app.update_window(floating, |_, window, cx| {
            host.read(cx)
                .panel(&history)
                .unwrap()
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx);
        })
        .unwrap();
        app.simulate_keystrokes(floating, "f6");
        app.run_until_parked();
        app.update_window(main.into(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        app.simulate_keystrokes(main.into(), "f6");
        app.update(|cx| {
            assert!(
                main.update(cx, |reader, window, _| reader
                    .page_focus()
                    .is_focused(window))
                    .unwrap()
            );
        });

        assert!(!VisualTestContext::from_window(main.into(), &app).simulate_close());
        app.run_until_parked();
        app.update(|cx| assert!(cx.windows().is_empty()));
        assert!(
            store
                .path(Preset::NeeViewClassic, WindowState::Normal)
                .exists()
        );

        let fresh = TestAppContext::single();
        fresh.update(|cx| {
            let main = open_window(fixture("sample.cbz"), launch, cx).unwrap();
            let host = main.dock_host(cx).unwrap().read(cx);
            assert_eq!(host.preset(), Preset::NeeViewClassic);
            let (id, _) = host.layout().locate(&history).unwrap();
            assert!(host.is_floating(&history));
            assert!(cx.windows().contains(&host.window_handle(id).unwrap()));
        });
    }

    #[test]
    fn theme_arguments_select_a_builtin_or_file_and_allow_safe_startup() {
        for (options, expected) in [
            (&[][..], None),
            (&["--theme", "system"][..], Some(ThemeSource::System)),
            (&["--theme", "light"][..], Some(ThemeSource::Light)),
            (&["--theme", "dark"][..], Some(ThemeSource::Dark)),
            (
                &["--theme-file", "reader.json5"][..],
                Some(ThemeSource::File("reader.json5".into())),
            ),
            (
                &["--safe-theme", "--theme-file", "reader.json5"][..],
                Some(ThemeSource::Safe),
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
    fn open_folder_expands_direct_archives_without_recursing_into_subdirectories() {
        let temporary = tempfile::tempdir().unwrap();
        let nested_dir = temporary.path().join("bonus");
        std::fs::create_dir(&nested_dir).unwrap();
        let sample = fixture("sample.cbz");
        std::fs::copy(&sample, temporary.path().join("Vol 10.cbz")).unwrap();
        std::fs::copy(&sample, temporary.path().join("Vol 2.cbz")).unwrap();
        std::fs::copy(&sample, nested_dir.join("hidden.cbz")).unwrap();
        let png = include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png");
        std::fs::write(nested_dir.join("hidden.png"), png).unwrap();

        let defaults = OpenOptions::default();
        assert_eq!(defaults.recursion, FolderRecursion::Unremembered);
        let mut book = open(temporary.path(), &defaults, stills(StillPolicy::default())).unwrap();
        // Each sample.cbz has 3 pages; bonus/ is NOT traversed under default Unremembered.
        assert_eq!(book.count(), 6);
        assert!(
            book.name(0).as_deref().unwrap().starts_with("Vol 2.cbz/"),
            "{:?}",
            book.name(0)
        );
        assert!(
            book.name(3).as_deref().unwrap().starts_with("Vol 10.cbz/"),
            "{:?}",
            book.name(3)
        );
        for index in 0..book.count() {
            assert!(
                !book.name(index).as_deref().unwrap().contains("bonus/"),
                "subdirectories must not be pulled in without recursion: {:?}",
                book.name(index)
            );
        }
        let first = book.order().request(0).unwrap();
        assert!(load_page(&mut book, first).is_ok());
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
    fn the_media_pack_is_optional_and_a_broken_one_leaves_videos_out() {
        const MEDIA: &str = "lt-media-format";
        let path = std::env::current_exe().unwrap();
        assert_eq!(
            sidecar_program(
                Some(path.clone().into_os_string()),
                Ok(PathBuf::new()),
                MEDIA
            ),
            Some(path.canonicalize().unwrap())
        );
        assert_eq!(sidecar_program(None, Ok(fixture("lt-app")), MEDIA), None);
        assert_eq!(
            sidecar_program(
                None,
                Err(std::io::Error::other("no executable path")),
                MEDIA
            ),
            None
        );
        // Without a variable, the program beside this one.
        let beside = path.with_file_name("lt-app-sibling");
        assert_eq!(
            sidecar_program(
                None,
                Ok(beside),
                path.file_name().unwrap().to_str().unwrap()
            ),
            Some(path.canonicalize().unwrap())
        );
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf();
        assert_eq!(
            sidecar_program(Some(directory.into_os_string()), Ok(PathBuf::new()), MEDIA),
            None
        );
        // A program that is not a worker never says hello.
        assert!(start_video_pages(PathBuf::from("/bin/true")).is_none());
        // Pages play through the stream worker beside the page worker.
        let pack = tempfile::tempdir().unwrap();
        let page_worker = pack.path().join("lt-media-format");
        assert_eq!(stream_program(&page_worker), None);
        std::fs::write(pack.path().join("lt-media-worker"), b"").unwrap();
        assert_eq!(
            stream_program(&page_worker),
            Some(pack.path().join("lt-media-worker"))
        );
        assert_eq!(video_stream_program(), None, "no pack beside the tests");
        // Without a pack beside the test binary, stills have no video provider.
        assert!(
            !stills(StillPolicy::default())
                .supports_extension(lt_format_api::MediaClass::Video, "mp4")
        );
    }

    /// The portable profile beside `program`, and a launch of it with
    /// `extra` arguments.
    fn portable_launch(
        program: &Path,
        extra: &[&str],
    ) -> (lt_settings::neeview::apply::ProfileTarget, clap::ArgMatches) {
        let environment = Environment {
            os: lt_platform::profile::Os::current(),
            home: None,
            xdg_config_home: None,
            xdg_data_home: None,
            app_data: None,
            executable_directory: Some(program.to_path_buf()),
        };
        let profile = Profile::resolve(ProfileMode::Portable, &environment).unwrap();
        let args = arguments()
            .try_get_matches_from(["lt-app", "--portable", "--blank"].iter().chain(extra))
            .unwrap();
        (import::profile_target(&profile), args)
    }

    /// Starts a launch of `target` with `args` from `base`, as `main` does.
    fn start(
        target: &lt_settings::neeview::apply::ProfileTarget,
        args: &clap::ArgMatches,
        base: &Path,
        probing: bool,
    ) -> Result<Session, ExitCode> {
        let request = command_line_request(args, base);
        match launch_start(args, request, true, base, probing, Some(target), false)? {
            Start::Ready(_, session) => Ok(session),
            Start::AfterShell(_) => panic!("the launch knew its books"),
        }
    }

    #[test]
    fn a_second_launch_hands_over_and_a_blank_one_asks_for_an_empty_window() {
        let directory = tempfile::tempdir().unwrap();
        let (target, args) = portable_launch(directory.path(), &[]);
        let Ok(Session {
            primary: Some(Primary { server, lock }),
            profile: None,
        }) = start(&target, &args, directory.path(), false)
        else {
            panic!("nothing was running");
        };
        // The running program holds the profile.
        assert!(import::session_lock(&target).is_err());
        let waiting = std::thread::spawn(move || server.wait().unwrap());
        assert_eq!(
            start(&target, &args, directory.path(), false).unwrap_err(),
            ExitCode::SUCCESS
        );
        let handoff = waiting.join().unwrap();
        assert!(handoff.arguments.is_empty() && handoff.new_window);
        drop(lock);
        assert!(import::session_lock(&target).is_ok());
    }

    #[test]
    fn a_launch_with_its_own_plugins_runs_the_profile_and_takes_later_launches() {
        let directory = tempfile::tempdir().unwrap();
        let plugins = directory.path().to_str().unwrap();
        let (target, own) = portable_launch(directory.path(), &["--plugin-dir", plugins]);
        let (_, plain) = portable_launch(directory.path(), &[]);
        let Ok(Session {
            primary: Some(Primary { server, lock }),
            profile: None,
        }) = start(&target, &own, directory.path(), false)
        else {
            panic!("nothing was running");
        };
        // Another launch with its own plugins does not hand its books over.
        assert_eq!(
            start(&target, &own, directory.path(), false).unwrap_err(),
            ExitCode::FAILURE
        );
        // A plain launch does.
        let waiting = std::thread::spawn(move || server.wait().unwrap());
        assert_eq!(
            start(&target, &plain, directory.path(), false).unwrap_err(),
            ExitCode::SUCCESS
        );
        waiting.join().unwrap();
        drop(lock);
    }

    #[test]
    fn a_launch_fails_while_another_session_holds_the_profile() {
        let directory = tempfile::tempdir().unwrap();
        let (target, args) = portable_launch(directory.path(), &[]);
        let command = import::session_lock(&target).unwrap();
        assert_eq!(
            start(&target, &args, directory.path(), false).unwrap_err(),
            ExitCode::FAILURE
        );
        assert_eq!(
            start(&target, &args, directory.path(), true).unwrap_err(),
            ExitCode::FAILURE
        );
        drop(command);
        // A probe takes the profile, but publishes nothing.
        let Ok(Session {
            primary: None,
            profile: Some(_profile),
        }) = start(&target, &args, directory.path(), true)
        else {
            panic!("the probe did not take the profile");
        };
        assert!(!target.config_dir.join("instance.lock").exists());
    }

    /// A link planted at the profile lock stops every kind of launch, and
    /// none creates the file it points to.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_launch_refuses_a_symlink_at_the_profile_lock() {
        let directory = tempfile::tempdir().unwrap();
        let (target, args) = portable_launch(directory.path(), &[]);
        let plugins = directory.path().to_str().unwrap();
        let (_, alone) = portable_launch(directory.path(), &["--plugin-dir", plugins]);
        let elsewhere = directory.path().join("elsewhere");
        std::os::unix::fs::symlink(
            &elsewhere,
            target.config_dir.join("neeview-import-session.lock"),
        )
        .unwrap();
        for (args, probing) in [(&args, false), (&alone, false), (&args, true)] {
            assert_eq!(
                start(&target, args, directory.path(), probing).unwrap_err(),
                ExitCode::FAILURE
            );
        }
        assert!(!elsewhere.exists());
        assert!(!target.config_dir.join("instance.lock").exists());
    }

    #[test]
    fn a_launch_that_cannot_hand_over_runs_alone() {
        let directory = tempfile::tempdir().unwrap();
        // No profile: nowhere to publish an address.
        let args = arguments()
            .try_get_matches_from(["lt-app", "--blank"])
            .unwrap();
        let request = command_line_request(&args, directory.path());
        assert!(matches!(
            start_session(&args, &request, true, directory.path(), false, None, &[]),
            Ok(Session {
                primary: None,
                profile: None,
            })
        ));
        // An instance directory that cannot be used is reported, not fatal:
        // the launch runs alone, holding the profile.
        let (target, args) = portable_launch(directory.path(), &[]);
        std::fs::create_dir_all(target.config_dir.join("instance.guard")).unwrap();
        let alone = start(&target, &args, directory.path(), false);
        assert!(
            matches!(
                alone,
                Ok(Session {
                    primary: None,
                    profile: Some(_),
                })
            ),
            "{alone:?}"
        );
        assert!(import::session_lock(&target).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_guard_link_runs_alone_when_the_profile_is_free_and_fails_when_held() {
        let directory = tempfile::tempdir().unwrap();
        let (target, args) = portable_launch(directory.path(), &[]);
        std::fs::create_dir_all(&target.config_dir).unwrap();
        let elsewhere = directory.path().join("elsewhere");
        std::os::unix::fs::symlink(&elsewhere, target.config_dir.join("instance.guard")).unwrap();
        // When the profile is free, the launch runs alone with the recovery notice.
        let alone = start(&target, &args, directory.path(), false);
        assert!(
            matches!(
                alone,
                Ok(Session {
                    primary: None,
                    profile: Some(_),
                })
            ),
            "{alone:?}"
        );
        // While the profile is held, both the guard refusal and lock failure stop the launch.
        assert_eq!(
            start(&target, &args, directory.path(), false).unwrap_err(),
            ExitCode::FAILURE
        );
        assert!(!elsewhere.exists());
    }
}

#[cfg(test)]
mod profile_routing_tests {
    use super::*;
    use lt_platform::profile::Os;

    #[test]
    fn only_independent_dual_overrides_are_standalone() {
        let dir = tempfile::tempdir().unwrap();
        let environment = Environment {
            os: Os::Linux,
            home: None,
            xdg_config_home: Some(dir.path().join("config")),
            xdg_data_home: Some(dir.path().join("data")),
            app_data: None,
            executable_directory: Some(dir.path().join("program")),
        };
        let native = Profile::resolve(ProfileMode::Native, &environment).unwrap();
        let settings = dir.path().join("session/settings.toml");
        let library = dir.path().join("session/library.sqlite");
        let beside_live_keymap = native.settings_path().with_file_name("session.toml");
        let select = |flags: &[&str], settings: Option<&Path>, library: Option<&Path>| {
            let mut args = vec![OsString::from("lt-app"), OsString::from("--blank")];
            args.extend(flags.iter().map(OsString::from));
            for (flag, path) in [("--settings", settings), ("--library", library)] {
                if let Some(path) = path {
                    args.extend([OsString::from(flag), path.as_os_str().to_owned()]);
                }
            }
            selected_profile_in(
                &arguments().try_get_matches_from(args).unwrap(),
                &environment,
            )
            .unwrap()
        };
        assert_eq!(select(&[], Some(&settings), Some(&library)), None);
        assert_eq!(
            select(&["--portable"], Some(&settings), Some(&library)),
            None
        );
        for (settings, library) in [
            (None, None),
            (Some(settings.as_path()), None),
            (None, Some(library.as_path())),
            (Some(beside_live_keymap.as_path()), Some(library.as_path())),
            (
                Some(settings.as_path()),
                Some(native.library_path().as_path()),
            ),
        ] {
            assert_eq!(select(&[], settings, library), Some(native.clone()));
        }
        assert_eq!(
            select(&["--import-wizard"], None, None),
            Some(native.clone())
        );
        let no_exe = Environment {
            executable_directory: None,
            ..environment.clone()
        };
        let portable_args = arguments()
            .try_get_matches_from(["lt-app", "--portable", "--blank"])
            .unwrap();
        assert_eq!(
            selected_profile_in(&portable_args, &no_exe),
            Err(ExitCode::from(2))
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let target = import::profile_target(&native);
            let _lock = import::session_lock(&target).unwrap();
            let linked_config = dir.path().join("linked-config");
            symlink(&target.config_dir, &linked_config).unwrap();
            let via_link = linked_config.join("session.toml");
            assert_eq!(
                select(&[], Some(&via_link), Some(&library)),
                Some(native.clone())
            );
            assert!(import::session_lock(&target).is_err());

            let data_parent = target.data_dir.parent().unwrap();
            std::fs::create_dir_all(data_parent).unwrap();
            let linked_data = dir.path().join("linked-data");
            symlink(data_parent, &linked_data).unwrap();
            let via_uncreated_dir = linked_data
                .join(target.data_dir.file_name().unwrap())
                .join(target.library_path().file_name().unwrap());
            assert!(!target.data_dir.exists());
            assert_eq!(
                select(&[], Some(&settings), Some(&via_uncreated_dir)),
                Some(native.clone())
            );

            std::fs::create_dir_all(&target.data_dir).unwrap();
            std::fs::write(target.library_path(), []).unwrap();
            let linked_library = dir.path().join("linked-library.sqlite");
            std::fs::hard_link(target.library_path(), &linked_library).unwrap();
            assert_eq!(
                select(&[], Some(&settings), Some(&linked_library)),
                Some(native)
            );
        }
    }

    #[test]
    fn tagged_apng_uses_the_still_colour_transform_during_playback() {
        use std::sync::atomic::AtomicBool;

        use lt_core::pyramid::TileKey;
        use lt_image::fixtures::{self, Frame as FixtureFrame};

        let dir = tempfile::tempdir().unwrap();
        let pixel = [120, 70, 40, 255];
        let frames = [
            FixtureFrame::solid(0, 0, 4, 2, pixel, 40),
            FixtureFrame::solid(0, 0, 4, 2, [60, 110, 80, 255], 60),
        ];
        let mut bytes = fixtures::apng(4, 2, &frames, 1, None);
        // Display P3 cICP chunk, between the IHDR and the animation.
        bytes.splice(33..33, *b"\0\0\0\x04cICP\x0c\x0d\0\x01\x6e\x03\xe3\xef");
        std::fs::write(dir.path().join("tagged.png"), bytes).unwrap();
        let book = crate::tests::scheduled_book(dir.path());
        let limits = Limits::default();
        let cancelled = Arc::new(AtomicBool::new(false));
        let job = book
            .job(0, Quality::Preview, None, DecodeUrgency::Visible, limits)
            .unwrap();
        let page = (job.work.data)(Arc::clone(&cancelled), Default::default())
            .unwrap()
            .page;
        let still = page.sprites.sprite(TileKey {
            level: 0,
            col: 0,
            row: 0,
        });
        let mut animation = page
            .animation
            .unwrap()
            .open(limits.scratch, &cancelled)
            .unwrap();
        let animated = animation.frame(0).unwrap();
        // A frame converts over its own bytes, as a still's does, with one
        // chunk of linear light beside it.
        assert_eq!(
            animation.conversion_workspace(),
            lt_raster::color::CONVERSION_CHUNK_BYTES
        );
        assert_ne!(
            &still.as_bytes()[..4],
            &[pixel[2], pixel[1], pixel[0], pixel[3]]
        );
        assert_eq!(&animated.as_bytes()[..4], &still.as_bytes()[..4]);
    }

    #[test]
    fn animated_fixtures_open_with_playback_and_svg_renders_sharply_when_enabled() {
        use std::sync::atomic::AtomicBool;

        use lt_core::pyramid::TileKey;
        use lt_format_api::{Disposal, PlayCount};
        use lt_format_host::animation::Container;
        use lt_image::fixtures::{self, Frame as FixtureFrame};

        let dir = tempfile::tempdir().unwrap();
        let frames = [
            FixtureFrame::solid(0, 0, 4, 2, [255, 0, 0, 255], 40).disposing(Disposal::Background),
            FixtureFrame::solid(0, 0, 4, 2, [0, 255, 0, 255], 60),
        ];
        std::fs::write(
            dir.path().join("1.gif"),
            fixtures::gif(4, 2, &frames, Some(1)),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("2.png"),
            fixtures::apng(4, 2, &frames, 2, Some(fixtures::BLUE)),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("5.svg"),
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="3072" height="3072">
                <rect width="3072" height="3072" fill="red"/>
            </svg>"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("3.webp"), fixtures::webp(4, 2, &frames, 2)).unwrap();
        std::fs::write(
            dir.path().join("4.svg"),
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32" viewBox="0 0 64 32">
                <rect width="32" height="32" fill="#ff0000"/>
                <rect x="32" width="32" height="32" fill="#0000ff"/>
            </svg>"##,
        )
        .unwrap();

        // With Image.Svg.IsEnabled = false, the SVG is not opened as a page.
        let no_svg = open(
            dir.path(),
            &OpenOptions::default(),
            stills_with(StillPolicy::default(), &StillProviders::builtin(false)),
        )
        .unwrap();
        assert_eq!(no_svg.count(), 3);

        // With Image.Svg.IsEnabled = true, the animated rasters and SVGs open.
        let book = crate::tests::scheduled_book(dir.path());
        assert_eq!(book.book.count(), 5);
        let limits = Limits {
            decoded: 32 * MIB,
            ..Limits::default()
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let expected = fixtures::expected(4, 2, &frames);

        let run_job = |index: usize| {
            let mut urgency = DecodeUrgency::Visible;
            for _ in 0..3 {
                let job = book
                    .job(index, Quality::Preview, None, urgency, limits)
                    .unwrap();
                match (job.work.data)(Arc::clone(&cancelled), Default::default()) {
                    Ok(output) => return output,
                    Err(DecodeFailure::Credit { bytes, .. }) => {
                        urgency = DecodeUrgency::Retry(bytes);
                    }
                    Err(other) => panic!("page {index} failed: {other:?}"),
                }
            }
            panic!("page {index} kept requesting credit");
        };

        for (index, container) in [
            (0, Container::Gif),
            (1, Container::Png),
            (2, Container::Webp),
        ] {
            let output = run_job(index);
            if container == Container::Png {
                // With playback off the page uses its PNG default image.
                // This APNG's first animation frame is red.
                let still = output.page.sprites.sprite(TileKey {
                    level: 0,
                    col: 0,
                    row: 0,
                });
                assert_eq!(&still.as_bytes()[..4], &[255, 0, 0, 255]);
            }
            let anim = output
                .page
                .animation
                .expect("small animated fixture attaches playback on final preview");
            assert_eq!(anim.container(), container);
            let mut opened = anim.open(limits.scratch, &cancelled).unwrap();
            assert_eq!(opened.description().frames.len(), 2);
            assert_eq!(opened.description().plays, PlayCount::Times(2));
            for (frame_index, rgba_pixels) in expected.iter().enumerate() {
                let bgra = opened.frame(frame_index).unwrap();
                let actual: Vec<[u8; 4]> = bgra
                    .as_bytes()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| [p[2], p[1], p[0], p[3]])
                    .collect();
                assert_eq!(&actual, rgba_pixels, "{container:?} frame {frame_index}");
            }
        }

        // SVG page attaches vector re-renderer and renders sharply at 512 px.
        let svg_out = run_job(3);
        assert!(svg_out.page.animation.is_none());
        let vector = svg_out
            .page
            .vector
            .expect("SVG attaches vector re-renderer");
        assert_eq!(vector.intrinsic_size(), (64, 32));
        let rasterize = |vector: &dyn lt_ui::reader::vector::PageVector, edge| {
            let mut credit = None;
            for _ in 0..3 {
                let job = vector.job(edge, credit, limits).unwrap();
                match (job.work.data)(Arc::clone(&cancelled), Default::default()) {
                    Ok(output) => return output.page.sprites,
                    Err(DecodeFailure::Credit { bytes, .. }) => credit = Some(bytes),
                    Err(other) => panic!("SVG failed: {other:?}"),
                }
            }
            panic!("SVG kept requesting credit");
        };
        let zoomed = rasterize(vector.as_ref(), 512);
        assert_eq!(
            (zoomed.pyramid().width(), zoomed.pyramid().height()),
            (512, 256)
        );

        // The full raster exceeds the decoded cache but a moderate zoom
        // target can be rendered directly from the vector preview.
        let preview = run_job(4);
        assert!(preview.detail.unwrap().frame_bytes > limits.decoded);
        let vector = preview
            .page
            .vector
            .expect("a preview can sharpen without a full raster");
        assert_eq!(vector.intrinsic_size(), (3072, 3072));
        let zoomed = rasterize(vector.as_ref(), 1536);
        assert_eq!(
            (zoomed.pyramid().width(), zoomed.pyramid().height()),
            (1536, 1536)
        );
    }
}
