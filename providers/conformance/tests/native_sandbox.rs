//! Test the installed native boundary before the fixture speaks the worker protocol.

#![cfg(all(
    target_os = "linux",
    target_env = "gnu",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use lt_format_api::wire::{Confinement, PROTOCOL_VERSION, WorkerMessage, encode};
use lt_format_api::{MediaClass, ProviderInfo};
use lt_format_host::plugins::{
    Activation, LICENSE_FILE, Loader, MANIFEST_FILE, ManagerConfig, PluginError, PluginManager,
    Roots, Store,
};
use lt_format_host::worker::{WorkerProvider, WorkerSpec};
use seccompiler::{SeccompAction, SeccompFilter, TargetArch};

const MARKER: &str = "LEAFTURN_NATIVE_TEST_MARKER";
const PLUGIN: &str = "org.example.native-entry";
const INHERITED_FD: i32 = 123;

#[test]
fn installed_plugins_are_confined_at_entry() {
    // A subprocess owns the test environment, cwd, and intentionally inherited
    // descriptor so concurrent tests cannot observe any of them.
    if let Ok(mode) = std::env::var(MARKER) {
        run_host(&mode);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("sentinel"), b"fixture").unwrap();
    let fixture = File::open(dir.path().join("sentinel")).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let has_static = build_fixtures(dir.path(), &root.join("tests/fixtures/native-entry.c"));
    let mut modes = vec![
        "dynamic",
        "low-fd",
        "bundled-low-fd",
        "no-abi",
        "no-grant",
        "no-close-range",
        "no-landlock",
        "no-seccomp",
        "no-exec",
    ];
    if has_static {
        modes.push("static");
    }
    for mode in modes {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "installed_plugins_are_confined_at_entry"])
            .current_dir(dir.path())
            .env(MARKER, mode);
        let inherited = fixture.as_raw_fd();
        let denied = match mode {
            "no-abi" => Some(libc::SYS_landlock_create_ruleset),
            "no-grant" => Some(libc::SYS_landlock_add_rule),
            "no-close-range" => Some(libc::SYS_close_range),
            "no-landlock" => Some(libc::SYS_landlock_restrict_self),
            "no-seccomp" => Some(libc::SYS_seccomp),
            "no-exec" => Some(libc::SYS_execveat),
            _ => None,
        };
        let filter = denied.map(deny_syscall);
        // SAFETY: dup2 and the installer for a precompiled seccomp program
        // make only async-signal-safe calls. The source file stays open.
        unsafe {
            command.pre_exec(move || {
                if inherited == INHERITED_FD {
                    if libc::fcntl(inherited, libc::F_SETFD, 0) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                } else if libc::dup2(inherited, INHERITED_FD) == -1 {
                    return Err(io::Error::last_os_error());
                }
                if let Some(filter) = &filter {
                    seccompiler::apply_filter(filter).map_err(|error| match error {
                        seccompiler::Error::Prctl(error) | seccompiler::Error::Seccomp(error) => {
                            error
                        }
                        _ => io::Error::from_raw_os_error(libc::EINVAL),
                    })?;
                }
                Ok(())
            });
        }
        let result = command.output().unwrap();
        assert!(
            result.status.success(),
            "{mode}: {}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    assert_eq!(fs::read(dir.path().join("sentinel")).unwrap(), b"fixture");
}

fn run_host(mode: &str) {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open("sentinel")
        .unwrap();
    // SAFETY: F_GETFD only checks whether this descriptor is open.
    assert_eq!(unsafe { libc::fcntl(INHERITED_FD, libc::F_GETFD) }, 0);
    if mode == "bundled-low-fd" {
        with_closed_stdio(|| {
            WorkerProvider::start(WorkerSpec::new(env!("CARGO_BIN_EXE_png-worker").into()))
        })
        .unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("plugins");
    let package = root.join("native-entry");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        package.join(MANIFEST_FILE),
        format!(
            "schema = 1\n[plugin]\nid = \"{PLUGIN}\"\nname = \"Entry fixture\"\nversion = \"1.0.0\"\napi = \"1.0\"\nkind = \"native\"\npayload = \"worker\"\nlicense = \"MIT\"\n[provides]\nmedia = [\"still\"]\nextensions = [\"png\"]\n[capabilities]\nrequest = [\"fd\"]\nmemory-mib = 512\n"
        ),
    )
    .unwrap();
    fs::write(package.join(LICENSE_FILE), "MIT License\n").unwrap();
    let binary = if mode == "static" {
        "static"
    } else {
        "dynamic"
    };
    fs::copy(binary, package.join("worker")).unwrap();
    let config = ManagerConfig::new(
        Roots::new([], None, Some(root), None),
        Store::new(dir.path().join("store")),
    );
    let mut manager = PluginManager::open(config.with_native()).unwrap();
    let status = manager.status(PLUGIN).unwrap();
    assert_eq!(status.activation, Activation::Disabled);
    let review = status.review().unwrap();
    manager.enable(&review).unwrap();
    let load = || manager.load(PLUGIN, &Loader::new());
    let result = if mode == "low-fd" {
        with_closed_stdio(load)
    } else {
        load()
    };
    if mode == "no-grant" {
        assert!(
            matches!(result.err(), Some(PluginError::Worker(error)) if error.starts_with("spawn failed:")),
            "a rejected file grant must abort before hello"
        );
    } else if matches!(
        mode,
        "no-abi" | "no-close-range" | "no-landlock" | "no-seccomp" | "no-exec"
    ) {
        let error = io::Error::from_raw_os_error(libc::EOPNOTSUPP);
        assert_eq!(
            result.err(),
            Some(PluginError::Worker(format!("spawn failed: {error}")))
        );
    } else {
        assert!(result.is_ok(), "{:?}", result.err());
    }
}

fn with_closed_stdio<T>(load: impl FnOnce() -> T) -> T {
    let stdio = [libc::STDIN_FILENO, libc::STDOUT_FILENO, libc::STDERR_FILENO];
    let copies = stdio.map(|fd| {
        // SAFETY: The self-spawned host has open stdio and owns these copies.
        let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 4) };
        assert!(copy >= 0, "{}", io::Error::last_os_error());
        unsafe { OwnedFd::from_raw_fd(copy) }
    });
    for fd in stdio {
        // SAFETY: This subprocess reserves its own standard descriptors for the test.
        assert_eq!(unsafe { libc::close(fd) }, 0);
    }
    let result = load();
    for (copy, fd) in copies.iter().zip(stdio) {
        // SAFETY: Restore each original descriptor after launching the worker.
        assert_eq!(unsafe { libc::dup2(copy.as_raw_fd(), fd) }, fd);
    }
    result
}

fn build_fixtures(dir: &Path, source: &Path) -> bool {
    let hello = WorkerMessage::HelloAck {
        protocol: PROTOCOL_VERSION,
        info: ProviderInfo {
            id: PLUGIN.into(),
            version: "1.0.0".into(),
            media: vec![MediaClass::Still],
            extensions: vec!["png".into()],
        },
        confinement: Confinement::default(),
    };
    let bytes = encode(&hello).unwrap();
    let bytes = bytes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");
    fs::write(dir.join("hello-ack.inc"), bytes).unwrap();
    let cc = std::env::var_os("CC").unwrap_or_else(|| OsString::from("cc"));
    let static_lib = Command::new(&cc)
        .arg("-print-file-name=libc.a")
        .output()
        .unwrap_or_else(|error| panic!("fixture compiler {cc:?}: {error}"));
    assert!(
        static_lib.status.success(),
        "fixture compiler {cc:?}: {}",
        String::from_utf8_lossy(&static_lib.stderr)
    );
    let static_lib = String::from_utf8_lossy(&static_lib.stdout);
    let has_static = Path::new(static_lib.trim()).is_file();
    if !has_static {
        eprintln!("Skipping the static fixture because {cc:?} cannot locate libc.a");
    }
    for (mode, flags) in [("dynamic", &[][..]), ("static", &["-static"][..])] {
        if mode == "static" && !has_static {
            continue;
        }
        let output = Command::new(&cc)
            .args(flags)
            .arg("-I")
            .arg(dir)
            .arg(source)
            .arg("-o")
            .arg(dir.join(mode))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{mode} fixture with {cc:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    has_static
}

fn deny_syscall(syscall: libc::c_long) -> seccompiler::BpfProgram {
    SeccompFilter::new(
        BTreeMap::from([(syscall, Vec::new())]),
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EOPNOTSUPP.cast_unsigned()),
        TargetArch::try_from(std::env::consts::ARCH).unwrap(),
    )
    .unwrap()
    .try_into()
    .unwrap()
}
