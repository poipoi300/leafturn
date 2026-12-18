//! The confined Linux Wasm helper refuses to run outside the launch it was
//! built for, and a component it cannot load never becomes a provider.

#![cfg(all(
    target_os = "linux",
    feature = "wasm",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use lt_format_host::CallDeadlines;
use lt_format_host::plugins::Loader;
use lt_format_host::source::MemorySource;
use lt_format_host::wasm::worker::{MemoryLimits, probe, start};
use lt_format_host::worker::StartError;

const HELPER: &str = env!("CARGO_BIN_EXE_lt-wasm-worker");

/// A worker cap no test runner's own cgroup is configured with. It is no
/// whole number of pages, so the kernel stores a smaller `memory.max`.
const MEMORY: MemoryLimits = MemoryLimits {
    guest: std::num::NonZeroUsize::new(64 << 20).unwrap(),
    worker: std::num::NonZeroU64::new(200_000_000).unwrap(),
};

fn helper(args: &[&str]) -> Output {
    Command::new(HELPER)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// Whether the user manager grants the capped scope `start` asks for.
fn user_scope_available() -> bool {
    Command::new("/usr/bin/systemd-run")
        .args([
            "--user",
            "--scope",
            "--quiet",
            &format!("--property=MemoryMax={}", MEMORY.worker),
            "--property=MemorySwapMax=0",
            "--",
            "/usr/bin/true",
        ])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|output| output.status.success())
}

/// What the helper must say about this test's own cgroup, which it inherits.
fn outside_scope_refusal() -> &'static str {
    let membership = std::fs::read_to_string("/proc/self/cgroup").unwrap();
    let scope = membership
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .filter(|path| !path.is_empty() && !path.split('/').any(|part| part == ".."));
    match scope {
        None => "Wasm worker: worker must be in a cgroup v2 child scope\n",
        Some(path)
            if !Path::new("/sys/fs/cgroup")
                .join(path)
                .join("memory.max")
                .exists() =>
        {
            "Wasm worker: No such file or directory (os error 2)\n"
        }
        Some(_) => "Wasm worker: worker cgroup memory limits do not match the launch\n",
    }
}

#[test]
fn the_helper_refuses_malformed_arguments() {
    let output = helper(&["1", "2"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "Wasm worker: expected guest and worker limits and five deadlines\n"
    );
    let output = helper(&["0", "1", "1", "1", "1", "1", "1"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).starts_with("Wasm worker: "),
        "{output:?}"
    );
}

#[test]
fn the_helper_refuses_to_run_outside_a_scope_with_its_memory_cap() {
    let guest = MEMORY.guest.to_string();
    let worker = MEMORY.worker.to_string();
    let output = helper(&[&guest, &worker, "1", "1", "1", "1", "1"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        outside_scope_refusal()
    );
}

#[test]
fn a_component_the_helper_cannot_load_never_becomes_a_provider() {
    let scoped = user_scope_available();
    let error = match start(
        Path::new(HELPER),
        MemorySource(b"not a component".to_vec().into()),
        MEMORY,
        CallDeadlines::default(),
    ) {
        Ok(_) => panic!("an unloadable component started"),
        Err(error) => error,
    };
    if scoped {
        // The helper ran in its capped scope, confined itself and only then
        // failed to compile the payload.
        let StartError::Hello(_, stderr) = &error else {
            panic!("{error}");
        };
        assert!(stderr.contains("Wasm worker: compile failed"), "{stderr}");
    } else {
        // Without a user manager the scope fails before the helper starts.
        eprintln!("skipped the helper: no disposable cgroup v2 scope from the user manager");
        match &error {
            StartError::Hello(_, stderr) => assert!(!stderr.contains("Wasm worker"), "{stderr}"),
            StartError::Spawn(spawn) => assert_eq!(spawn.kind(), std::io::ErrorKind::NotFound),
            _ => panic!("{error}"),
        }
    }
}

#[test]
fn the_probe_refuses_to_pass_outside_a_scope_with_its_memory_cap() {
    let output = helper(&["--probe", &MEMORY.worker.to_string()]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        outside_scope_refusal()
    );
}

#[test]
fn the_probe_passes_only_where_the_user_manager_grants_a_capped_scope() {
    let scoped = user_scope_available();
    let probed = probe(Path::new(HELPER), Duration::from_secs(5));
    assert_eq!(Loader::probe_wasm_worker(Path::new(HELPER)), probed);
    match &probed {
        Ok(()) => assert!(scoped, "the probe passed without a capped scope"),
        Err(reason) => {
            assert!(
                std::env::var_os("LT_REQUIRE_WASM_SCOPE").is_none(),
                "LT_REQUIRE_WASM_SCOPE is set, but the confined Wasm worker cannot run: {reason}"
            );
            // Within a granted scope, only a kernel without Landlock or
            // seccomp keeps the helper from confining itself, or a runner
            // too loaded to answer in time.
            assert!(
                !scoped
                    || reason
                        .to_string()
                        .starts_with("Wasm worker: confinement is incomplete")
                    || !reason.is_definite(),
                "{reason}"
            );
            eprintln!("the confined Wasm worker cannot run here: {reason}");
        }
    }
}
