//! Runtime conformance for the Wasmtime helper in a capped Linux user scope.

#![cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use conformance::{FAULT_GUEST, PNG_GUEST, fixtures};
use lt_fault::Mode;
use lt_format_api::{DecodeRequest, DecodeTarget, FormatProvider, ProviderError};
use lt_format_host::CallDeadlines;
use lt_format_host::conformance::decode;
use lt_format_host::plugins::WorkerBound;
use lt_format_host::source::MemorySource;
use lt_format_host::wasm::worker::{MemoryLimits, start};
use lt_png::PngProvider;

const FULL: DecodeRequest = DecodeRequest {
    index: 0,
    target: DecodeTarget::Full,
};

fn helper() -> PathBuf {
    std::env::var_os("LT_TEST_WASM_WORKER_BIN").map_or_else(
        || PathBuf::from(env!("CARGO_BIN_EXE_spike-d-wasm-png-worker")),
        PathBuf::from,
    )
}

fn user_scope_available() -> bool {
    let result = Command::new("/usr/bin/systemd-run")
        .args([
            "--user",
            "--scope",
            "--quiet",
            "--property=MemoryMax=128M",
            "--property=MemorySwapMax=0",
            "--",
            "/usr/bin/true",
        ])
        .stdin(Stdio::null())
        .output();
    let available = result.as_ref().is_ok_and(|output| output.status.success());
    if !available {
        assert!(
            std::env::var_os("LT_TEST_WASM_WORKER_BIN").is_none(),
            "{result:?}"
        );
        eprintln!("skipped: no disposable cgroup v2 scope from the user manager");
    }
    available
}

#[test]
fn capped_confined_workers_decode_and_survive_replacement() {
    if !user_scope_available() {
        return;
    }
    let memory = MemoryLimits {
        guest: (2_usize << 30).try_into().unwrap(),
        worker: (192_u64 << 20).try_into().unwrap(),
    };
    let deadlines = CallDeadlines::default();
    let mut png = start(
        &helper(),
        WorkerBound::Scope,
        MemorySource(PNG_GUEST.into()),
        memory,
        deadlines,
    )
    .unwrap();
    let confinement = png.stats().confinement;
    assert!(confinement.seccomp && confinement.no_new_privs && confinement.landlock_abi >= 1);
    let input = MemorySource(fixtures::png(128, 128).into());
    let expected = decode(
        &mut PngProvider::default(),
        Box::new(input.clone()),
        FULL,
        u64::MAX,
    )
    .unwrap();
    assert_eq!(
        decode(&mut png, Box::new(input), FULL, u64::MAX).unwrap(),
        expected
    );

    let mut fault = start(
        &helper(),
        WorkerBound::Scope,
        MemorySource(FAULT_GUEST.into()),
        memory,
        deadlines,
    )
    .unwrap();
    let pid = fault.pid().unwrap();
    let membership = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
    let path = membership.trim().strip_prefix("0::/").unwrap();
    let cgroup = Path::new("/sys/fs/cgroup").join(path);
    let max = std::fs::read_to_string(cgroup.join("memory.max")).unwrap();
    assert_eq!(max.trim(), memory.worker.to_string());
    let mut session = fault
        .open(Box::new(MemorySource(Mode::Tile.source().into())))
        .unwrap();
    let before = session.describe().unwrap();
    let mut archive = fault
        .open(Box::new(MemorySource(Mode::List.source().into())))
        .unwrap();
    let member = archive.list(0, 1).unwrap().entries.remove(0).token;
    assert_eq!(
        archive.read_member(member, u32::MAX),
        Err(ProviderError::Unsupported)
    );
    let result = decode(
        &mut fault,
        Box::new(MemorySource(Mode::Alloc.source().into())),
        FULL,
        u64::MAX,
    );
    assert_eq!(result.err(), Some(ProviderError::WorkerGone));
    let deadline = Instant::now() + deadlines.start + Duration::from_secs(2);
    while fault.restart_pending().unwrap_or_else(|error| {
        panic!("replacement failed: {error}, {:?}", fault.stats());
    }) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_ne!(fault.pid(), Some(pid));
    assert_eq!(session.describe().unwrap(), before);
    assert_eq!(
        archive.read_member(member, u32::MAX),
        Err(ProviderError::SessionExpired)
    );
    assert_eq!(fault.stats().failures, 1);
}
