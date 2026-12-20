//! The confined Linux Wasm helper refuses to run outside the launch it was
//! built for, and a component it cannot load never becomes a provider.

#![cfg(all(
    target_os = "linux",
    feature = "wasm",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use std::collections::BTreeMap;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use lt_format_host::CallDeadlines;
use lt_format_host::plugins::{Loader, WorkerBound};
use lt_format_host::source::MemorySource;
use lt_format_host::wasm::worker::{MemoryLimits, probe, start};
use lt_format_host::worker::StartError;
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule,
};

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

/// Starts the helper on a payload that is no component, held by `bound`:
/// in a scope with [`MEMORY`], or under the address space such a payload
/// gets.
fn start_unloadable(bound: WorkerBound) -> StartError {
    let payload = b"not a component";
    let memory = match bound {
        WorkerBound::Scope => MEMORY,
        WorkerBound::AddressSpace => {
            MemoryLimits::for_plugin(bound, MEMORY.guest, payload.len() as u64)
        }
    };
    match start(
        Path::new(HELPER),
        bound,
        MemorySource(payload.to_vec().into()),
        memory,
        CallDeadlines::default(),
    ) {
        Ok(_) => panic!("an unloadable component started"),
        Err(error) => error,
    }
}

#[test]
fn a_component_the_helper_cannot_load_never_becomes_a_provider() {
    // Under an address-space limit, with or without a user manager, the
    // helper confined itself and only then failed to compile the payload.
    let error = start_unloadable(WorkerBound::AddressSpace);
    let StartError::Hello(_, stderr) = &error else {
        panic!("{error}");
    };
    assert!(stderr.contains("Wasm worker: compile failed"), "{error:?}");

    let scoped = user_scope_available();
    let error = start_unloadable(WorkerBound::Scope);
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

/// The largest bundled guest compiles and answers its hello under the
/// address space its grant gives it, so the base holds a real component's
/// compiler and runtime.
#[test]
fn the_epub_guest_starts_under_the_address_space_its_grant_gives_it() {
    use lt_format_api::FormatProvider as _;

    let memory = MemoryLimits::for_plugin(
        WorkerBound::AddressSpace,
        std::num::NonZeroUsize::new(256 << 20).unwrap(),
        conformance::EPUB_GUEST.len() as u64,
    );
    let worker = start(
        Path::new(HELPER),
        WorkerBound::AddressSpace,
        MemorySource(conformance::EPUB_GUEST.into()),
        memory,
        CallDeadlines::default(),
    )
    .unwrap();
    assert_eq!(worker.info().id, "org.leafturn.epub");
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

/// Runs the helper with `args` and its address space limited to `limit`
/// bytes, soft and hard.
fn helper_within(limit: u64, args: &[&str]) -> Output {
    helper_within_failing(limit, None, args)
}

/// [`helper_within`], with `filter` installed on the helper before it runs.
fn helper_within_failing(limit: u64, filter: Option<BpfProgram>, args: &[&str]) -> Output {
    let mut command = Command::new(HELPER);
    command.args(args).stdin(Stdio::null());
    // SAFETY: the hook makes async-signal-safe syscalls only; the filter
    // was compiled before the fork.
    unsafe {
        command.pre_exec(move || {
            let limit = libc::rlimit {
                rlim_cur: limit,
                rlim_max: limit,
            };
            if libc::setrlimit(libc::RLIMIT_AS, &raw const limit) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            if let Some(filter) = &filter {
                seccompiler::apply_filter(filter).map_err(|error| match error {
                    seccompiler::Error::Prctl(error) | seccompiler::Error::Seccomp(error) => error,
                    _ => std::io::Error::from_raw_os_error(libc::EINVAL),
                })?;
            }
            Ok(())
        });
    }
    command.output().unwrap()
}

/// A seccomp filter that answers `call` with `errno` when `rule` matches
/// (always, without one) and lets every other call through.
fn failing(call: i64, rule: Option<SeccompRule>, errno: i32) -> BpfProgram {
    let filter = SeccompFilter::new(
        BTreeMap::from([(call, rule.into_iter().collect())]),
        SeccompAction::Allow,
        SeccompAction::Errno(errno.cast_unsigned()),
        std::env::consts::ARCH.try_into().unwrap(),
    )
    .unwrap();
    filter.try_into().unwrap()
}

/// #408: a probe that runs short of memory or descriptors while it confines
/// itself gets no answer (exit 75), so the reader holds Wasm plugins and asks
/// again; any other error from the kernel is still a refusal.
#[test]
fn a_probe_short_of_memory_while_confining_gives_no_answer() {
    // Creating the ruleset passes no flags; the ABI version query passes one.
    let creating_ruleset = SeccompRule::new(vec![
        SeccompCondition::new(2, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, 0).unwrap(),
    ])
    .unwrap();
    let cases = [
        (
            "landlock_create_ruleset",
            failing(
                libc::SYS_landlock_create_ruleset,
                Some(creating_ruleset.clone()),
                libc::ENOMEM,
            ),
            libc::ENOMEM,
            Some(75),
        ),
        (
            "landlock_create_ruleset descriptors",
            failing(
                libc::SYS_landlock_create_ruleset,
                Some(creating_ruleset.clone()),
                libc::EMFILE,
            ),
            libc::EMFILE,
            Some(75),
        ),
        (
            "landlock_restrict_self",
            failing(libc::SYS_landlock_restrict_self, None, libc::ENOMEM),
            libc::ENOMEM,
            Some(75),
        ),
        (
            "seccomp",
            failing(libc::SYS_seccomp, None, libc::ENOMEM),
            libc::ENOMEM,
            Some(75),
        ),
        (
            "landlock_create_ruleset refused",
            failing(
                libc::SYS_landlock_create_ruleset,
                Some(creating_ruleset),
                libc::EPERM,
            ),
            libc::EPERM,
            Some(1),
        ),
        (
            "landlock_restrict_self refused",
            failing(libc::SYS_landlock_restrict_self, None, libc::EPERM),
            libc::EPERM,
            Some(1),
        ),
        (
            "seccomp refused",
            failing(libc::SYS_seccomp, None, libc::EINVAL),
            libc::EINVAL,
            Some(1),
        ),
    ];
    let worker = MEMORY.worker.to_string();
    for (step, filter, errno, code) in cases {
        let output = helper_within_failing(
            MEMORY.worker.get(),
            Some(filter),
            &["--address-space", "--probe", &worker],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        let expected_error = std::io::Error::from_raw_os_error(errno).to_string();
        assert_eq!(output.status.code(), code, "{step}: {output:?}");
        assert!(
            stderr.contains("confinement is incomplete:") && stderr.contains(&expected_error),
            "{step}: unexpected stderr: {stderr:?}"
        );
    }
}

#[test]
fn the_helper_refuses_to_run_without_the_address_space_limit_it_was_given() {
    let worker = MEMORY.worker.to_string();
    let guest = MEMORY.guest.to_string();
    let refusal = "Wasm worker: worker address-space limit does not match the launch\n";
    for args in [
        vec!["--address-space", "--probe", &worker],
        vec!["--address-space", &guest, &worker, "1", "1", "1", "1", "1"],
    ] {
        // No limit at all, or one other than the launch's.
        for output in [
            helper(&args),
            helper_within(MEMORY.worker.get() + 4096, &args),
        ] {
            assert_eq!(output.status.code(), Some(1), "{args:?}");
            assert_eq!(String::from_utf8_lossy(&output.stderr), refusal, "{args:?}");
        }
    }
    // With exactly its limit, the probe confines itself and passes.
    let output = helper_within(
        MEMORY.worker.get(),
        &["--address-space", "--probe", &worker],
    );
    assert!(output.status.success(), "{output:?}");
}

/// #385: where no user manager answers, as in the Flatpak, the probe finds
/// that the helper confines itself under an address-space limit instead.
/// The user manager is put out of this test's reach by running it again in
/// a process whose bus addresses lead nowhere.
#[test]
fn without_a_user_manager_the_probe_finds_an_address_space_limit() {
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "probe_without_a_user_manager",
            "--ignored",
            "--nocapture",
        ])
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent/bus")
        .env("XDG_RUNTIME_DIR", "/nonexistent")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{output:?}"
    );
}

#[test]
#[ignore = "run by without_a_user_manager_the_probe_finds_an_address_space_limit"]
fn probe_without_a_user_manager() {
    if std::env::var_os("XDG_RUNTIME_DIR").as_deref() != Some("/nonexistent".as_ref()) {
        eprintln!("not run: the user manager is within reach");
        return;
    }
    let probed = Loader::probe_wasm_worker(Path::new(HELPER));
    assert_eq!(probed, Ok(WorkerBound::AddressSpace));
}

#[test]
fn the_probe_prefers_a_scope_where_the_user_manager_grants_a_capped_scope() {
    let scoped = user_scope_available();
    // Long enough that a loaded runner's user manager still answers.
    let probed = probe(Path::new(HELPER), Duration::from_secs(30));
    assert_eq!(
        Loader::probe_wasm_worker_within(Path::new(HELPER), Duration::from_secs(30)),
        probed
    );
    match &probed {
        Ok(WorkerBound::Scope) => assert!(scoped, "the probe passed without a capped scope"),
        Ok(WorkerBound::AddressSpace) => {
            assert!(
                !scoped,
                "the user manager grants a capped scope, but the probe passed only without one"
            );
            assert!(
                std::env::var_os("LT_REQUIRE_WASM_SCOPE").is_none(),
                "LT_REQUIRE_WASM_SCOPE is set, but the helper runs without a scope"
            );
            eprintln!("the confined Wasm worker runs here under an address-space limit");
        }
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
                        .starts_with("no capped scope: Wasm worker: confinement is incomplete")
                    || !reason.is_definite(),
                "{reason}"
            );
            eprintln!("the confined Wasm worker cannot run here: {reason}");
        }
    }
}
