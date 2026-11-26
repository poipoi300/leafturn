//! `repro-check` and `repro-env`: build the release binaries from two clean
//! checkouts whose paths differ in length, and prove the bytes agree.

pub mod check;
pub mod diagnose;
pub mod env;

use std::io::Write;
use std::path::{Path, PathBuf};

use env::{BuildEnv, Layout, Os};

/// Usage lines shown when the arguments do not parse.
pub const USAGE: &str =
    "repro-check [--rev <git rev>] [--work-dir <dir>] [--jobs <n>] [--bin <name>]... [--keep]
                    [--rustc-wrapper <path>] [--cargo <path>] [--git <path>] [--rustc <path>] [--diffoscope <path>]
       repro-env [--target-dir <dir>] [--epoch <seconds>]";

/// Why a reproducibility task failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The arguments do not match [`USAGE`].
    #[error("usage: {USAGE}\n{0}")]
    Usage(String),
    /// A file or directory could not be used.
    #[error("{path}: {source}")]
    Io {
        /// What was being touched.
        path: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// A tool did not run or exited unsuccessfully.
    #[error("{0}")]
    Tool(String),
    /// The report could not be written.
    #[error("cannot write the report: {0}")]
    Output(std::io::Error),
    /// The builds disagree, or carry a host path.
    #[error("builds are not reproducible:\n{0}")]
    Differ(String),
}

pub(crate) fn at(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.display().to_string(),
        source,
    }
}

/// `CARGO_HOME`, falling back to `~/.cargo` as Cargo does.
fn cargo_home() -> Result<PathBuf, Error> {
    if let Some(home) = std::env::var_os("CARGO_HOME") {
        return Ok(PathBuf::from(home));
    }
    std::env::home_dir()
        .map(|home| home.join(".cargo"))
        .ok_or_else(|| Error::Tool("neither CARGO_HOME nor a home directory is set".to_owned()))
}

/// Runs a repro task named by `task` with its `arguments`.
pub fn run(
    task: &str,
    arguments: &[String],
    root: &Path,
    out: &mut dyn Write,
) -> Result<(), Error> {
    match task {
        "repro-check" => check::run(arguments, root, out),
        _ => env_task(arguments, root, out),
    }
}

/// `repro-env`: print raw `NAME=value` lines for `$GITHUB_ENV` (not shell `eval`).
fn env_task(arguments: &[String], root: &Path, out: &mut dyn Write) -> Result<(), Error> {
    let mut target_dir = root.join("target");
    let mut epoch = None;
    let mut rest = arguments.iter();
    while let Some(argument) = rest.next() {
        let mut value = |flag: &str| {
            rest.next()
                .ok_or_else(|| Error::Usage(format!("`{flag}` needs a value")))
        };
        match argument.as_str() {
            "--target-dir" => target_dir = PathBuf::from(value("--target-dir")?),
            "--epoch" => {
                epoch =
                    Some(value("--epoch")?.parse::<u64>().map_err(|_| {
                        Error::Usage("`--epoch` needs a number of seconds".to_owned())
                    })?);
            }
            other => return Err(Error::Usage(format!("unknown argument `{other}`"))),
        }
    }
    let layout = Layout {
        root: root.to_owned(),
        cargo_home: cargo_home()?,
        sysroot: check::sysroot(std::ffi::OsStr::new("rustc"), root)?,
        target_dir,
    };
    let epoch = match epoch {
        Some(epoch) => epoch,
        None => check::commit_epoch(std::ffi::OsStr::new("git"), root, "HEAD")?,
    };
    print_env(&env::build_env(&layout, Os::host(), epoch), out)
}

fn print_env(build: &BuildEnv, out: &mut dyn Write) -> Result<(), Error> {
    let rustflags = build.plain_rustflags().ok_or_else(|| {
        Error::Tool(
            "a path holds whitespace or shell-special characters, which RUSTFLAGS cannot carry safely; build from a plain path"
                .to_owned(),
        )
    })?;
    let mut lines = vec![format!("RUSTFLAGS={rustflags}")];
    lines.extend(
        build
            .set
            .iter()
            .map(|(name, value)| format!("{name}={value}")),
    );
    for line in lines {
        writeln!(out, "{line}").map_err(Error::Output)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn the_env_task_prints_assignments_a_release_job_can_export() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut out = Vec::new();
        run(
            "repro-env",
            &args(&["--target-dir", "/tmp/lt-target", "--epoch", "1700000000"]),
            root,
            &mut out,
        )
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        let first = text.lines().next().unwrap();
        assert!(
            first.starts_with("RUSTFLAGS=--remap-path-prefix="),
            "{text}"
        );
        assert!(first.contains("=/leafturn"), "{text}");
        assert!(first.contains("/tmp/lt-target=/target"), "{text}");
        assert!(text.contains("\nSOURCE_DATE_EPOCH=1700000000\n"), "{text}");
        assert!(text.contains("\nCARGO_INCREMENTAL=0\n"), "{text}");
    }

    #[test]
    fn the_env_task_defaults_the_epoch_to_the_head_commit() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut out = Vec::new();
        run("repro-env", &[], root, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let epoch = text
            .lines()
            .find_map(|line| line.strip_prefix("SOURCE_DATE_EPOCH="))
            .unwrap();
        assert!(epoch.parse::<u64>().unwrap() > 1_600_000_000, "{text}");
    }

    #[test]
    fn bad_arguments_name_the_problem() {
        let root = Path::new(".");
        for (words, message) in [
            (&["--target-dir"][..], "`--target-dir` needs a value"),
            (
                &["--epoch", "soon"][..],
                "`--epoch` needs a number of seconds",
            ),
            (&["--bogus"][..], "unknown argument `--bogus`"),
        ] {
            let error = run("repro-env", &args(words), root, &mut Vec::new()).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[test]
    fn a_path_with_whitespace_is_refused_rather_than_split() {
        let layout = Layout {
            root: "/work/my checkout".into(),
            cargo_home: "/cargo".into(),
            sysroot: "/rustup".into(),
            target_dir: "/work/my checkout/t".into(),
        };
        let build = env::build_env(&layout, Os::Linux, 7);
        let error = print_env(&build, &mut Vec::new()).unwrap_err();
        assert!(error.to_string().contains("whitespace"), "{error}");
    }
}
