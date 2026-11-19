//! Exercise the binary through its process entry point.

use std::process::Command;

#[test]
fn scaffold_starts_and_exits_successfully() {
    let status = Command::new(env!("CARGO_BIN_EXE_lt-app"))
        .status()
        .expect("launch lt-app");
    assert!(status.success());
}
