//! Builds the first-party guests for `wasm32-unknown-unknown` and wraps each
//! core module as a component, the way Wasmtime's own test programs do.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const GUESTS: [&str; 2] = ["lt-png-guest", "lt-fault-guest"];
const TARGET: &str = "wasm32-unknown-unknown";

/// Variables through which a coverage or lint run would leak host-only
/// flags (such as `-C instrument-coverage`) into the guest build.
const HOST_ONLY: [&str; 7] = [
    "CARGO_ENCODED_RUSTFLAGS",
    "RUSTFLAGS",
    "CARGO_BUILD_RUSTFLAGS",
    "CARGO_ENCODED_RUSTDOCFLAGS",
    "RUSTDOCFLAGS",
    "RUSTC_WORKSPACE_WRAPPER",
    "CARGO_TARGET_DIR",
];

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("set by cargo"));
    let workspace = manifest.join("../..");
    for watched in [
        "wit",
        "crates/lt-format-api",
        "providers/lt-format-guest",
        "providers/lt-png",
        "providers/lt-png-guest",
        "providers/lt-fault",
        "providers/lt-fault-guest",
        "Cargo.lock",
    ] {
        println!(
            "cargo::rerun-if-changed={}",
            workspace.join(watched).display()
        );
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("set by cargo"));
    let target_dir = out.join("guests");
    let mut cargo = Command::new(env::var_os("CARGO").expect("set by cargo"));
    cargo
        .current_dir(&workspace)
        .args([
            "build",
            "--locked",
            "--release",
            "--target",
            TARGET,
            "--target-dir",
        ])
        .arg(&target_dir);
    for guest in GUESTS {
        cargo.args(["-p", guest]);
    }
    for name in HOST_ONLY {
        cargo.env_remove(name);
    }
    // Wasmtime compiles Wasm SIMD on every target it JITs for; the png
    // crate's filters vectorise with it.
    cargo.env("CARGO_ENCODED_RUSTFLAGS", "-Ctarget-feature=+simd128");
    for (name, _) in env::vars_os() {
        if name
            .to_str()
            .is_some_and(|name| name.starts_with("CARGO_TARGET_") && name.ends_with("_RUSTFLAGS"))
        {
            cargo.env_remove(name);
        }
    }
    let status = cargo.status().expect("cargo runs");
    assert!(
        status.success(),
        "building the Wasm guests failed; is the {TARGET} target installed?"
    );
    for guest in GUESTS {
        let name = guest.replace('-', "_");
        let core = target_dir
            .join(TARGET)
            .join("release")
            .join(format!("{name}.wasm"));
        componentize(&core, &out.join(format!("{name}.component.wasm")));
    }
}

fn componentize(core: &Path, component: &Path) {
    let module =
        std::fs::read(core).unwrap_or_else(|error| panic!("reading {}: {error}", core.display()));
    let encoded = wit_component::ComponentEncoder::default()
        .module(&module)
        .and_then(|encoder| encoder.validate(true).encode())
        .unwrap_or_else(|error| panic!("componentizing {}: {error:?}", core.display()));
    std::fs::write(component, encoded).expect("OUT_DIR is writable");
}
