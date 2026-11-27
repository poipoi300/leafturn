//! Builds the first-party guests and the SDK's starter plugin for
//! `wasm32-unknown-unknown` and wraps each core module as a component, the
//! way Wasmtime's own test programs do.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const GUESTS: [&str; 3] = ["lt-png-guest", "lt-fault-guest", "lt-epub-guest"];
const STARTER: &str = "sdk/starter-wasm-plugin";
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
        "providers/lt-epub",
        "providers/lt-epub-guest",
        "sdk/wit",
        "sdk/starter-wasm-plugin/Cargo.toml",
        "sdk/starter-wasm-plugin/Cargo.lock",
        "sdk/starter-wasm-plugin/src",
        "Cargo.lock",
    ] {
        println!(
            "cargo::rerun-if-changed={}",
            workspace.join(watched).display()
        );
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("set by cargo"));
    let target_dir = out.join("guests");
    for guest in GUESTS {
        // The guests are rlibs so a native workspace build never links them;
        // only this wasm32 build asks for the cdylib a component needs.
        let mut cargo = cargo(&workspace);
        cargo
            .args([
                "rustc",
                "--locked",
                "--release",
                "--crate-type",
                "cdylib",
                "--target",
                TARGET,
                "-p",
                guest,
            ])
            .arg("--target-dir")
            .arg(&target_dir);
        build(cargo, guest);
    }
    // The SDK starter is a project of its own, as a third party's plugin
    // is: it builds from its own manifest and lockfile, against the WIT the
    // SDK ships, with nothing from this workspace.
    let starter = workspace.join(STARTER);
    let mut cargo = cargo(&starter);
    cargo
        .args(["build", "--locked", "--release", "--target", TARGET])
        .arg("--manifest-path")
        .arg(starter.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir);
    build(cargo, STARTER);
    for name in GUESTS
        .iter()
        .map(|guest| guest.replace('-', "_"))
        .chain(["starter_wasm_plugin".to_owned()])
    {
        let core = target_dir
            .join(TARGET)
            .join("release")
            .join(format!("{name}.wasm"));
        componentize(&core, &out.join(format!("{name}.component.wasm")));
    }
}

/// A nested cargo run in `dir` without the outer build's host-only
/// settings.
fn cargo(dir: &Path) -> Command {
    let mut cargo = Command::new(env::var_os("CARGO").expect("set by cargo"));
    cargo.current_dir(dir);
    for name in HOST_ONLY {
        cargo.env_remove(name);
    }
    for (name, _) in env::vars_os() {
        if name.to_str().is_some_and(host_only) {
            cargo.env_remove(name);
        }
    }
    // cargo-llvm-cov instruments through its own rustc wrapper; a guest
    // build must not run through it.
    if env::var_os("__CARGO_LLVM_COV_RUSTC_WRAPPER").is_some() {
        cargo.env_remove("RUSTC_WRAPPER");
    }
    cargo
}

fn build(mut cargo: Command, what: &str) {
    let status = cargo.status().expect("cargo runs");
    assert!(
        status.success(),
        "building {what} failed; is the {TARGET} target installed?"
    );
}

/// Per-target rustflags and cargo-llvm-cov's wrapper settings.
fn host_only(name: &str) -> bool {
    (name.starts_with("CARGO_TARGET_") && name.ends_with("_RUSTFLAGS"))
        || name.starts_with("__CARGO_LLVM_COV")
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
