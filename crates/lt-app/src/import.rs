//! Headless `import neeview <dir|backup.zip>` CLI subcommand.
//!
//! Runs completely without opening any GUI window, display connection, audio
//! sink.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Arg, ArgAction, ArgMatches, Command, value_parser};
use lt_platform::profile::{Environment, Profile as PlatformProfile, ProfileMode};
use lt_settings::keymap::KeymapFile;
use lt_settings::neeview::apply::{ImportSummary, ProfileTarget, apply_to_profile};
use lt_settings::neeview::dry_run;
use lt_settings::neeview::paths::{Entry, PathMap, PathStyle, Probe};
use lt_settings::neeview::schema::Schema;
use lt_settings::neeview::source::Profile as NeeViewProfile;

/// Defines the `import` subcommand tree (`import neeview <dir|backup.zip>`).
pub(super) fn command() -> Command {
    Command::new("import")
        .about("Import settings and library data from another reader")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .subcommand(
            Command::new("neeview")
                .about("Import a NeeView 46.3 profile directory or .nvzip backup")
                .arg(
                    Arg::new("source")
                        .required(true)
                        .value_name("DIR|BACKUP.ZIP")
                        .value_parser(value_parser!(PathBuf))
                        .help("NeeView profile directory or backup archive (.nvzip/.zip)"),
                )
                .arg(
                    Arg::new("dry-run")
                        .long("dry-run")
                        .action(ArgAction::SetTrue)
                        .help("Stage and print the import report without writing to any profile"),
                )
                .arg(
                    Arg::new("map")
                        .long("map")
                        .value_name("WINDOWS=NATIVE")
                        .action(ArgAction::Append)
                        .help(
                            r"Map a Windows drive or UNC prefix to a native path (e.g. D:\Manga=/mnt/manga or \\NAS\Comics=/mnt/comics)",
                        ),
                )
                .arg(
                    Arg::new("probe")
                        .long("probe")
                        .action(ArgAction::SetTrue)
                        .help("Check whether mapped native locations exist on disk"),
                )
                .arg(
                    Arg::new("profile")
                        .long("profile")
                        .value_name("DIR")
                        .value_parser(value_parser!(PathBuf))
                        .conflicts_with("portable")
                        .help("Write imported files into this profile directory instead of the default profile"),
                )
                .arg(
                    Arg::new("portable")
                        .long("portable")
                        .action(ArgAction::SetTrue)
                        .help("Target the portable profile beside the executable"),
                )
                .arg(
                    Arg::new("json")
                        .long("json")
                        .action(ArgAction::SetTrue)
                        .help("Print the structured import summary as JSON"),
                ),
        )
}

struct FileSystemProbe;

impl Probe for FileSystemProbe {
    fn find(&self, native: &str) -> Option<Entry> {
        let metadata = std::fs::metadata(native).ok()?;
        Some(if metadata.is_dir() {
            Entry::Directory
        } else {
            Entry::File
        })
    }
}

/// Runs the `import` subcommand against standard I/O and the process environment.
pub(super) fn run(matches: &ArgMatches) -> ExitCode {
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    execute(
        matches,
        &Environment::from_process(),
        &mut stdout,
        &mut stderr,
    )
}

/// Executes the `import` subcommand with injected environment and streams.
pub(super) fn execute(
    matches: &ArgMatches,
    environment: &Environment,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> ExitCode {
    match matches.subcommand() {
        Some(("neeview", args)) => match run_neeview(args, environment, out) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                let _ = writeln!(err, "{message}");
                ExitCode::from(2)
            }
        },
        _ => {
            let _ = writeln!(err, "expected subcommand `neeview`");
            ExitCode::from(2)
        }
    }
}

fn resolve_target(args: &ArgMatches, environment: &Environment) -> Result<ProfileTarget, String> {
    if let Some(directory) = args.get_one::<PathBuf>("profile") {
        return Ok(ProfileTarget::single(directory));
    }
    let mode = if args.get_flag("portable") {
        ProfileMode::Portable
    } else {
        ProfileMode::Native
    };
    let resolved = PlatformProfile::resolve(mode, environment).map_err(|e| e.to_string())?;
    Ok(profile_target(&resolved))
}

pub(super) fn profile_target(profile: &PlatformProfile) -> ProfileTarget {
    ProfileTarget::new(
        profile.instance_directory(),
        profile
            .library_path()
            .parent()
            .expect("profile has a data directory"),
    )
}

/// Independent settings and library overrides can run in their own session.
pub(super) fn uses_profile_files(args: &ArgMatches, profile: &PlatformProfile) -> bool {
    let (Some(settings), Some(library)) = (
        args.get_one::<PathBuf>("settings"),
        args.get_one::<PathBuf>("library"),
    ) else {
        return true;
    };
    let profile_settings = profile.settings_path();
    same_profile_file(settings, &profile_settings)
        || same_profile_file(
            KeymapFile::beside(settings).path(),
            KeymapFile::beside(&profile_settings).path(),
        )
        || same_profile_file(library, &profile.library_path())
}

pub(super) fn same_profile_file(left: &Path, right: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if let (Ok(left), Ok(right)) = (left.metadata(), right.metadata())
            && (left.dev(), left.ino()) == (right.dev(), right.ino())
        {
            return true;
        }
    }
    #[cfg(windows)]
    if let (Ok(left), Ok(right)) = (
        lt_source::FileSource::path_stamp(left),
        lt_source::FileSource::path_stamp(right),
    ) && left.id.is_some()
        && left.id == right.id
    {
        return true;
    }

    let resolve = |path: &Path| {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        absolute.canonicalize().unwrap_or_else(|_| {
            // The reader may create both the file and its parent directories.
            // Resolve any alias in the nearest existing directory.
            absolute
                .ancestors()
                .skip(1)
                .filter(|ancestor| ancestor.is_dir())
                .find_map(|ancestor| {
                    let resolved = ancestor.canonicalize().ok()?;
                    let suffix = absolute.strip_prefix(ancestor).ok()?;
                    Some(resolved.join(suffix))
                })
                .unwrap_or(absolute)
        })
    };
    let (left, right) = (resolve(left), resolve(right));
    if cfg!(windows) {
        left.as_os_str().eq_ignore_ascii_case(right.as_os_str())
    } else {
        left == right
    }
}

/// Prevents a headless import from changing the files behind a running
/// reader's settings model. The interactive wizard holds this same lock.
pub(super) fn session_lock(target: &ProfileTarget) -> Result<File, String> {
    let directory = &target.config_dir;
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let path = directory.join("neeview-import-session.lock");
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    lock.try_lock().map_err(|error| {
        format!("Could not acquire the profile lock. Close other Leafturn sessions using this profile and retry. {}: {error}", path.display())
    })?;
    Ok(lock)
}

fn run_neeview(
    args: &ArgMatches,
    environment: &Environment,
    out: &mut dyn Write,
) -> Result<(), String> {
    let source = args
        .get_one::<PathBuf>("source")
        .ok_or_else(|| "missing source path".to_owned())?;
    let dry_run_only = args.get_flag("dry-run");
    let probe = args.get_flag("probe");
    let json_output = args.get_flag("json");

    let mut map = PathMap::new(PathStyle::native());
    for rule in args.get_many::<String>("map").into_iter().flatten() {
        map.add_rule(rule).map_err(|error| error.to_string())?;
    }

    let profile = NeeViewProfile::open(source).map_err(|error| error.to_string())?;
    let plan = dry_run(
        &profile,
        Schema::neeview_46_3(),
        &map,
        probe.then_some(&FileSystemProbe as &dyn Probe),
    )
    .map_err(|error| error.to_string())?;

    if dry_run_only {
        if json_output {
            let text = ImportSummary::dry_run(&plan)
                .to_json_pretty()
                .map_err(|error| error.to_string())?;
            writeln!(out, "{text}").map_err(|error| error.to_string())?;
        } else {
            write!(out, "{}", plan.report).map_err(|error| error.to_string())?;
            writeln!(out, "Source fingerprint: {}", plan.fingerprint.0)
                .map_err(|error| error.to_string())?;
            writeln!(out, "Dry run only: no target profile files were written.")
                .map_err(|error| error.to_string())?;
        }
        return Ok(());
    }

    let target = resolve_target(args, environment)?;
    let _lock = session_lock(&target)?;
    let apply_report = apply_to_profile(&plan, &target).map_err(|error| error.to_string())?;

    if json_output {
        let text = ImportSummary::applied(&plan, apply_report)
            .to_json_pretty()
            .map_err(|error| error.to_string())?;
        writeln!(out, "{text}").map_err(|error| error.to_string())?;
    } else {
        write!(out, "{}", plan.report).map_err(|error| error.to_string())?;
        write!(out, "{apply_report}").map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_platform::profile::Os;

    fn sample_source(dir: &Path) -> PathBuf {
        let source = dir.join("nv");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(
            source.join("UserSetting.json"),
            r#"{ "Format": "NeeView/46.3.0", "Config": { "Theme": { "ThemeType": "Light" } } }"#,
        )
        .unwrap();
        source
    }

    #[test]
    fn execute_supports_dry_run_json_native_and_portable_targets() {
        let dir = tempfile::tempdir().unwrap();
        let source = sample_source(dir.path());
        let portable_dir = dir.path().join("portable");
        let env = Environment {
            os: Os::Linux,
            home: Some(dir.path().join("home")),
            xdg_config_home: Some(dir.path().join("cfg")),
            xdg_data_home: Some(dir.path().join("data")),
            app_data: None,
            executable_directory: Some(portable_dir.clone()),
        };

        // Dry run JSON
        let matches = command()
            .try_get_matches_from([
                "import",
                "neeview",
                source.to_str().unwrap(),
                "--dry-run",
                "--json",
            ])
            .unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            execute(&matches, &env, &mut out, &mut err),
            ExitCode::SUCCESS
        );
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\"dry_run\": true"), "{text}");
        assert!(err.is_empty());

        // Native target (XDG config + data)
        let matches = command()
            .try_get_matches_from(["import", "neeview", source.to_str().unwrap()])
            .unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            execute(&matches, &env, &mut out, &mut err),
            ExitCode::SUCCESS
        );
        assert!(dir.path().join("cfg/leafturn/settings.toml").exists());
        assert!(
            dir.path()
                .join("data/leafturn/neeview-import-state.json")
                .exists()
        );

        // Portable target
        let matches = command()
            .try_get_matches_from(["import", "neeview", source.to_str().unwrap(), "--portable"])
            .unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        assert_eq!(
            execute(&matches, &env, &mut out, &mut err),
            ExitCode::SUCCESS
        );
        assert!(portable_dir.join("settings.toml").exists());
        assert!(portable_dir.join("neeview-import-state.json").exists());
    }
}
