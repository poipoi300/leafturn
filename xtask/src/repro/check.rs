//! `repro-check`: two clean checkouts at paths of different lengths, one
//! release build each, and a byte-for-byte comparison of what they ship.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use super::diagnose::{self, Pair};
use super::env::{self, Layout, Os, RELEASE_BINS};
use super::{Error, at, cargo_home};

/// Directory names under the work directory; their lengths differ on purpose.
pub const CHECKOUTS: [&str; 2] = ["short", "much-longer-checkout-path"];

struct Options {
    rev: String,
    work_dir: PathBuf,
    jobs: Option<String>,
    bins: Vec<String>,
    keep: bool,
    wrapper: Option<OsString>,
    cargo: OsString,
    git: OsString,
    rustc: OsString,
    diffoscope: OsString,
}

fn parse(arguments: &[String]) -> Result<Options, Error> {
    let mut options = Options {
        rev: "HEAD".to_owned(),
        work_dir: std::env::temp_dir().join("lt-repro"),
        jobs: None,
        bins: Vec::new(),
        keep: false,
        wrapper: None,
        cargo: "cargo".into(),
        git: "git".into(),
        rustc: "rustc".into(),
        diffoscope: "diffoscope".into(),
    };
    let mut rest = arguments.iter();
    while let Some(argument) = rest.next() {
        let mut value = |flag: &str| {
            rest.next()
                .ok_or_else(|| Error::Usage(format!("`{flag}` needs a value")))
        };
        match argument.as_str() {
            "--rev" => options.rev = value("--rev")?.clone(),
            "--work-dir" => options.work_dir = PathBuf::from(value("--work-dir")?),
            "--jobs" => {
                let jobs = value("--jobs")?;
                if jobs.parse::<u32>().is_ok_and(|jobs| jobs > 0) {
                    options.jobs = Some(jobs.clone());
                } else {
                    return Err(Error::Usage("`--jobs` needs a positive number".to_owned()));
                }
            }
            "--bin" => options.bins.push(value("--bin")?.clone()),
            "--keep" => options.keep = true,
            "--rustc-wrapper" => options.wrapper = Some(value("--rustc-wrapper")?.into()),
            "--cargo" => options.cargo = value("--cargo")?.into(),
            "--git" => options.git = value("--git")?.into(),
            "--rustc" => options.rustc = value("--rustc")?.into(),
            "--diffoscope" => options.diffoscope = value("--diffoscope")?.into(),
            other => return Err(Error::Usage(format!("unknown argument `{other}`"))),
        }
    }
    if options.bins.is_empty() {
        options.bins = RELEASE_BINS.map(str::to_owned).to_vec();
    }
    Ok(options)
}

/// Runs a tool to completion and returns its standard output.
fn capture(command: &mut Command, what: &str) -> Result<String, Error> {
    let output = command
        .output()
        .map_err(|error| Error::Tool(format!("{what}: cannot start: {error}")))?;
    if !output.status.success() {
        return Err(Error::Tool(format!(
            "{what} failed ({}):\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim_end()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The toolchain sysroot `rustc` reports for the checkout at `dir`.
pub fn sysroot(rustc: &OsStr, dir: &Path) -> Result<PathBuf, Error> {
    let printed = capture(
        Command::new(rustc)
            .args(["--print", "sysroot"])
            .current_dir(dir),
        "rustc --print sysroot",
    )?;
    Ok(PathBuf::from(printed))
}

/// The commit time of `rev`, which pins `SOURCE_DATE_EPOCH`.
pub fn commit_epoch(git: &OsStr, repo: &Path, rev: &str) -> Result<u64, Error> {
    let printed = capture(
        Command::new(git)
            .arg("-C")
            .arg(repo)
            .args(["log", "-1", "--format=%ct", rev]),
        "git log",
    )?;
    printed
        .parse()
        .map_err(|_| Error::Tool(format!("git log printed `{printed}`, not a commit time")))
}

/// Unpacks the tracked files of `rev` into the new directory `dest`.
fn export(git: &OsStr, repo: &Path, rev: &str, dest: &Path) -> Result<(), Error> {
    fs::create_dir_all(dest).map_err(at(dest))?;
    let mut archive = Command::new(git)
        .arg("-C")
        .arg(repo)
        .args(["archive", "--format=tar", rev])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| Error::Tool(format!("git archive: cannot start: {error}")))?;
    let stream = archive.stdout.take().expect("stdout is piped");
    let unpacked = Command::new("tar")
        .arg("-x")
        .arg("-C")
        .arg(dest)
        .stdin(stream)
        .output()
        .map_err(|error| Error::Tool(format!("tar: cannot start: {error}")))?;
    let archived = archive
        .wait_with_output()
        .map_err(|error| Error::Tool(format!("git archive: {error}")))?;
    if !archived.status.success() {
        return Err(Error::Tool(format!(
            "git archive {rev} failed:\n{}",
            String::from_utf8_lossy(&archived.stderr).trim_end()
        )));
    }
    if !unpacked.status.success() {
        return Err(Error::Tool(format!(
            "tar failed:\n{}",
            String::from_utf8_lossy(&unpacked.stderr).trim_end()
        )));
    }
    Ok(())
}

/// One release binary as built.
struct Artifact {
    name: String,
    path: PathBuf,
    sha256: String,
    size: usize,
}

struct Built {
    root: PathBuf,
    seconds: u64,
    artifacts: Vec<Artifact>,
}

struct Setup<'a> {
    options: &'a Options,
    repo: &'a Path,
    cargo_home: &'a Path,
    sysroot: &'a Path,
    epoch: u64,
}

fn apply_build_env(
    command: &mut Command,
    build_env: &env::BuildEnv,
    wrapper: Option<&OsStr>,
    jobs: Option<&str>,
) {
    command.env("CARGO_ENCODED_RUSTFLAGS", build_env.encoded_rustflags());
    for variable in &build_env.unset {
        command.env_remove(variable);
    }
    for (variable, value) in &build_env.set {
        command.env(variable, value);
    }
    if let Some(wrapper) = wrapper {
        command.env("RUSTC_WRAPPER", wrapper);
    }
    if let Some(jobs) = jobs {
        command.env("CARGO_BUILD_JOBS", jobs);
    }
}

fn build(setup: &Setup<'_>, name: &str) -> Result<Built, Error> {
    let options = setup.options;
    let root = options.work_dir.join(name);
    let store = options.work_dir.join("artifacts").join(name);
    for dir in [&root, &store] {
        if dir.exists() {
            fs::remove_dir_all(dir).map_err(at(dir))?;
        }
    }
    fs::create_dir_all(&store).map_err(at(&store))?;
    export(&options.git, setup.repo, &options.rev, &root)?;
    let layout = Layout {
        root: root.clone(),
        cargo_home: setup.cargo_home.to_owned(),
        sysroot: setup.sysroot.to_owned(),
        target_dir: root.join("target"),
    };
    let build_env = env::build_env(&layout, Os::host(), setup.epoch);
    let mut cargo = Command::new(&options.cargo);
    cargo
        .current_dir(&root)
        .args(["build", "--locked", "--release", "--target-dir"])
        .arg(&layout.target_dir);
    for bin in &options.bins {
        cargo.args(["--bin", bin]);
    }
    apply_build_env(
        &mut cargo,
        &build_env,
        options.wrapper.as_deref(),
        options.jobs.as_deref(),
    );
    let started = Instant::now();
    let status = cargo
        .status()
        .map_err(|error| Error::Tool(format!("cargo build: cannot start: {error}")))?;
    if !status.success() {
        return Err(Error::Tool(format!(
            "cargo build failed ({status}) in {}",
            root.display()
        )));
    }
    let seconds = started.elapsed().as_secs();
    let mut artifacts = Vec::new();
    for bin in &options.bins {
        let file = Os::host().executable(bin);
        let built = layout.target_dir.join("release").join(&file);
        let kept = store.join(&file);
        fs::copy(&built, &kept).map_err(at(&built))?;
        let bytes = fs::read(&kept).map_err(at(&kept))?;
        artifacts.push(Artifact {
            name: bin.clone(),
            path: kept,
            sha256: diagnose::sha256(&bytes),
            size: bytes.len(),
        });
    }
    // The next build starts from an empty target; keep peak disk to one build.
    if !options.keep {
        fs::remove_dir_all(&root).map_err(at(&root))?;
    }
    Ok(Built {
        root,
        seconds,
        artifacts,
    })
}

/// Runs diffoscope when it is installed, saving its text report beside the artifacts.
fn diffoscope(tool: &OsStr, work_dir: &Path, a: &Artifact, b: &Artifact) -> Option<String> {
    let report = work_dir.join(format!("diffoscope-{}.txt", a.name));
    let status = Command::new(tool)
        .arg("--text")
        .arg(&report)
        .arg(&a.path)
        .arg(&b.path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    // diffoscope exits 1 when it found differences, which is the case it is run for.
    (status.code() == Some(1)).then(|| format!("diffoscope report: {}", report.display()))
}

fn push_needle(needles: &mut Vec<String>, path: &Path) {
    let raw = path.display().to_string();
    if !raw.is_empty() && !needles.contains(&raw) {
        needles.push(raw);
    }
    if let Ok(canonical) = fs::canonicalize(path) {
        let resolved = canonical.display().to_string();
        if !resolved.is_empty() && !needles.contains(&resolved) {
            needles.push(resolved);
        }
    }
}

/// The report for binaries that differ or embed a host path.
fn diagnose_all(
    options: &Options,
    built: &[Built],
    cargo_home: &Path,
    sysroot: &Path,
) -> Result<String, Error> {
    let mut report = String::new();
    let mut host_paths = Vec::new();
    for one in built {
        push_needle(&mut host_paths, &one.root);
    }
    push_needle(&mut host_paths, cargo_home);
    push_needle(&mut host_paths, sysroot);
    for (a, b) in built[0].artifacts.iter().zip(&built[1].artifacts) {
        let bytes = [
            fs::read(&a.path).map_err(at(&a.path))?,
            fs::read(&b.path).map_err(at(&b.path))?,
        ];
        for (checkout, data) in built.iter().zip(&bytes) {
            for leak in diagnose::leaks(&a.name, data, &host_paths) {
                report.push_str(&format!("{leak} (build in {})\n", checkout.root.display()));
            }
        }
        if a.sha256 != b.sha256 {
            report.push_str(&diagnose::explain(&Pair {
                name: &a.name,
                a: &bytes[0],
                b: &bytes[1],
            }));
            if let Some(line) = diffoscope(&options.diffoscope, &options.work_dir, a, b) {
                report.push_str(&format!("  {line}\n"));
            }
        }
    }
    Ok(report)
}

/// Builds the release binaries from two checkouts and compares them.
pub fn run(arguments: &[String], repo: &Path, out: &mut dyn Write) -> Result<(), Error> {
    let options = parse(arguments)?;
    let epoch = commit_epoch(&options.git, repo, &options.rev)?;
    let cargo_home = cargo_home()?;
    let sysroot = sysroot(&options.rustc, repo)?;
    let setup = Setup {
        options: &options,
        repo,
        cargo_home: &cargo_home,
        sysroot: &sysroot,
        epoch,
    };
    let say = |out: &mut dyn Write, line: String| writeln!(out, "{line}").map_err(Error::Output);
    say(
        out,
        format!(
            "repro-check: {} at SOURCE_DATE_EPOCH {epoch}, binaries {}",
            options.rev,
            options.bins.join(", ")
        ),
    )?;
    let mut built = Vec::new();
    for name in CHECKOUTS {
        let one = build(&setup, name)?;
        say(
            out,
            format!(
                "built {} ({} characters) in {} s",
                one.root.display(),
                one.root.as_os_str().len(),
                one.seconds
            ),
        )?;
        for artifact in &one.artifacts {
            say(
                out,
                format!(
                    "  {}  {:>10} bytes  {}",
                    artifact.sha256, artifact.size, artifact.name
                ),
            )?;
        }
        built.push(one);
    }
    let differing = built[0]
        .artifacts
        .iter()
        .zip(&built[1].artifacts)
        .filter(|(a, b)| a.sha256 != b.sha256)
        .count();
    let report = diagnose_all(&options, &built, &cargo_home, &sysroot)?;
    if differing == 0 && report.is_empty() {
        let count = built[0].artifacts.len();
        return say(
            out,
            format!(
                "reproducible: {count} binaries are bit-identical across checkouts of {} and {} characters",
                built[0].root.as_os_str().len(),
                built[1].root.as_os_str().len()
            ),
        );
    }
    Err(Error::Differ(format!(
        "{differing} of {} binaries differ\n{report}",
        built[0].artifacts.len()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn the_two_checkouts_differ_in_path_length() {
        assert_ne!(CHECKOUTS[0].len(), CHECKOUTS[1].len());
    }

    #[test]
    fn arguments_set_the_options_and_default_to_the_release_binaries() {
        let defaults = parse(&[]).unwrap();
        assert_eq!(defaults.rev, "HEAD");
        assert_eq!(defaults.bins, RELEASE_BINS);
        assert!(!defaults.keep && defaults.jobs.is_none());
        let options = parse(&args(&[
            "--rev",
            "v1",
            "--work-dir",
            "/w",
            "--jobs",
            "4",
            "--bin",
            "lt-app",
            "--keep",
            "--rustc-wrapper",
            "sccache",
            "--cargo",
            "c",
            "--git",
            "g",
            "--rustc",
            "r",
            "--diffoscope",
            "d",
        ]))
        .unwrap();
        assert_eq!(options.rev, "v1");
        assert_eq!(options.work_dir, Path::new("/w"));
        assert_eq!(options.jobs.as_deref(), Some("4"));
        assert_eq!(options.bins, ["lt-app"]);
        assert!(options.keep);
        assert_eq!(options.wrapper.as_deref(), Some(OsStr::new("sccache")));
        assert_eq!(options.cargo, "c");
        assert_eq!(options.git, "g");
        assert_eq!(options.rustc, "r");
        assert_eq!(options.diffoscope, "d");
    }

    #[test]
    fn bad_arguments_name_the_problem() {
        for (words, message) in [
            (&["--rev"][..], "`--rev` needs a value"),
            (&["--jobs", "0"][..], "`--jobs` needs a positive number"),
            (&["--jobs", "many"][..], "`--jobs` needs a positive number"),
            (&["--nope"][..], "unknown argument `--nope`"),
        ] {
            let error = parse(&args(words)).err().unwrap();
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[test]
    fn missing_tools_are_reported_by_name() {
        let error = commit_epoch(OsStr::new("no-such-git"), Path::new("."), "HEAD").unwrap_err();
        assert!(
            error.to_string().contains("git log: cannot start"),
            "{error}"
        );
        let error = sysroot(OsStr::new("no-such-rustc"), Path::new(".")).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("rustc --print sysroot: cannot start"),
            "{error}"
        );
    }

    #[cfg(unix)]
    mod end_to_end {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        fn script(path: &Path, body: &str) {
            fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }

        /// A repository with one commit, and fake `cargo`, `rustc` and `diffoscope`.
        struct Fixture {
            dir: tempfile::TempDir,
        }

        impl Fixture {
            fn new(cargo_body: &str) -> Self {
                let dir = tempfile::tempdir().unwrap();
                let repo = dir.path().join("repo");
                fs::create_dir_all(&repo).unwrap();
                fs::write(repo.join("Cargo.toml"), "[workspace]\n").unwrap();
                for command in [
                    &["init", "-q"][..],
                    &["add", "."],
                    &[
                        "-c",
                        "user.name=t",
                        "-c",
                        "user.email=t@example.com",
                        "commit",
                        "-q",
                        "-m",
                        "x",
                    ],
                ] {
                    let status = Command::new("git")
                        .arg("-C")
                        .arg(&repo)
                        .args(command)
                        .status()
                        .unwrap();
                    assert!(status.success());
                }
                script(&dir.path().join("cargo"), cargo_body);
                script(&dir.path().join("rustc"), "echo /fake/sysroot");
                script(
                    &dir.path().join("diffoscope"),
                    "echo difference > \"$2\"; exit 1",
                );
                Self { dir }
            }

            fn run(&self, extra: &[&str]) -> Result<String, String> {
                let tool = |name: &str| self.dir.path().join(name).display().to_string();
                let mut words = vec![
                    "--work-dir".to_owned(),
                    self.dir.path().join("work").display().to_string(),
                    "--cargo".to_owned(),
                    tool("cargo"),
                    "--rustc".to_owned(),
                    tool("rustc"),
                    "--diffoscope".to_owned(),
                    tool("diffoscope"),
                    "--bin".to_owned(),
                    "lt-app".to_owned(),
                ];
                words.extend(extra.iter().map(|word| (*word).to_owned()));
                let mut out = Vec::new();
                super::super::run(&words, &self.dir.path().join("repo"), &mut out)
                    .map(|()| String::from_utf8(out).unwrap())
                    .map_err(|error| error.to_string())
            }
        }

        /// Writes `$1` as the binary, finding `--target-dir` among the arguments.
        fn fake_cargo(binary: &str) -> String {
            format!(
                "while [ $# -gt 0 ]; do [ \"$1\" = --target-dir ] && t=$2; shift; done\n\
                 mkdir -p \"$t/release\"\n{binary} > \"$t/release/lt-app\""
            )
        }

        #[test]
        fn identical_builds_pass_and_leave_only_the_artifacts() {
            let fixture = Fixture::new(&fake_cargo("printf 'same bytes everywhere'"));
            let report = fixture.run(&["--jobs", "4"]).unwrap();
            assert!(
                report.contains("repro-check: HEAD at SOURCE_DATE_EPOCH "),
                "{report}"
            );
            assert!(
                report.contains("reproducible: 1 binaries are bit-identical across checkouts of "),
                "{report}"
            );
            let work = fixture.dir.path().join("work");
            assert!(!work.join("short").exists());
            assert!(work.join("artifacts/short/lt-app").is_file());
        }

        #[test]
        fn builds_run_without_a_wrapper_unless_one_is_requested() {
            let fixture = Fixture::new(&fake_cargo(
                "printf 'wrapper=[%s] seed=[%s]' \"$RUSTC_WRAPPER\" \"$SOURCE_DATE_EPOCH\"",
            ));
            fixture.run(&[]).unwrap();
            let kept =
                fs::read_to_string(fixture.dir.path().join("work/artifacts/short/lt-app")).unwrap();
            assert!(kept.starts_with("wrapper=[] seed=["), "{kept}");
            fixture.run(&["--rustc-wrapper", "sccache"]).unwrap();
            let kept =
                fs::read_to_string(fixture.dir.path().join("work/artifacts/short/lt-app")).unwrap();
            assert!(kept.starts_with("wrapper=[sccache] seed=["), "{kept}");
        }

        #[test]
        fn a_seed_in_the_callers_environment_does_not_reach_the_build() {
            let layout = Layout {
                root: "/work/short".into(),
                cargo_home: "/cargo".into(),
                sysroot: "/fake/sysroot".into(),
                target_dir: "/work/short/target".into(),
            };
            let build_env = env::build_env(&layout, Os::host(), 7);
            let mut command = Command::new("sh");
            command
                .args(["-c", "printf 'seed=[%s]' \"$CONST_RANDOM_SEED\""])
                .env("CONST_RANDOM_SEED", "leaked");
            apply_build_env(&mut command, &build_env, None, None);
            let output = command.output().unwrap();
            assert!(output.status.success());
            assert_eq!(String::from_utf8(output.stdout).unwrap(), "seed=[]");
        }

        #[test]
        fn an_embedded_sysroot_fails_even_when_both_builds_match() {
            let fixture = Fixture::new(&fake_cargo(
                "printf 'panic at /fake/sysroot/lib/rustlib/src/rust/library/core.rs'",
            ));
            let error = fixture.run(&[]).unwrap_err();
            assert!(error.contains("lt-app embeds `/fake/sysroot`"), "{error}");
        }

        #[test]
        fn keep_retains_the_checkouts() {
            let fixture = Fixture::new(&fake_cargo("printf same"));
            fixture.run(&["--keep"]).unwrap();
            let work = fixture.dir.path().join("work");
            assert!(work.join("short/Cargo.toml").is_file());
            assert!(work.join("much-longer-checkout-path/Cargo.toml").is_file());
        }

        #[test]
        fn a_checkout_path_in_the_binary_is_a_failure_with_a_diagnosis() {
            let fixture = Fixture::new(&fake_cargo(
                "printf 'panic at %s/src/lib.rs padding' \"$PWD\"",
            ));
            let error = fixture.run(&[]).unwrap_err();
            assert!(
                error.contains("builds are not reproducible:\n1 of 1 binaries differ"),
                "{error}"
            );
            assert!(error.contains("lt-app embeds `"), "{error}");
            assert!(error.contains("first difference at byte"), "{error}");
            assert!(
                error.contains("string(s) only in the second build"),
                "{error}"
            );
            assert!(error.contains("diffoscope report: "), "{error}");
            assert!(
                fixture
                    .dir
                    .path()
                    .join("work/diffoscope-lt-app.txt")
                    .is_file()
            );
        }

        #[test]
        fn a_failed_build_names_the_checkout() {
            let fixture = Fixture::new("exit 3");
            let error = fixture.run(&[]).unwrap_err();
            assert!(error.contains("cargo build failed"), "{error}");
            assert!(error.contains("short"), "{error}");
        }

        #[test]
        fn an_unknown_revision_is_reported() {
            let fixture = Fixture::new(&fake_cargo("printf same"));
            let error = fixture.run(&["--rev", "no-such-rev"]).unwrap_err();
            assert!(error.contains("git log failed"), "{error}");
        }

        #[test]
        fn a_broken_archive_is_reported() {
            let fixture = Fixture::new(&fake_cargo("printf same"));
            script(
                &fixture.dir.path().join("git-wrapper"),
                "if [ \"$3\" = archive ]; then echo broken >&2; exit 9; fi\nexec git \"$@\"",
            );
            let wrapper = fixture.dir.path().join("git-wrapper").display().to_string();
            let error = fixture.run(&["--git", &wrapper]).unwrap_err();
            assert!(error.contains("git archive HEAD failed"), "{error}");
        }
    }
}
