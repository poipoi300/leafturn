//! Distant seeks on remote ZIP books, measured through the product path.
//!
//! The medium is simulated: [`lt_source::Link`] bills each read a round trip
//! plus its transfer time on a virtual clock, so a run replays exactly and
//! costs no wall-clock time. Decode time is wall-clock. A blocked mount is
//! either a gate the harness holds shut or a real kernel-blocked read.

pub mod blocked;
pub mod fixture;
pub mod measure;
pub mod mount;
pub mod report;

/// Dispatches CLI arguments for the `remote-zip` binary: `mount ...` runs the
/// native mount check, and all other arguments run the simulated share report.
///
/// # Errors
///
/// Returns a human-readable argument, I/O, or measurement failure.
pub fn run_cli(args: impl IntoIterator<Item = String>) -> Result<String, String> {
    let mut args = args.into_iter().peekable();
    if args.peek().is_some_and(|first| first == "mount") {
        let _ = args.next();
        let config = mount::MountConfig::parse(args)?;
        mount::run_report(&config)
    } else {
        let config = report::Config::parse(args)?;
        report::run(&config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_dispatches_mount_and_default_modes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_string_lossy().into_owned();
        let mount_out = run_cli(
            [
                "mount",
                "--source",
                &path,
                "--mount",
                &path,
                "--entries",
                "40",
                "--samples",
                "1",
                "--edge",
                "32",
                "--cancel-after-ms",
                "0",
            ]
            .into_iter()
            .map(ToString::to_string),
        )
        .unwrap();
        assert!(mount_out.contains("## Native mount distant-seek verification"));
        assert!(run_cli(["--bogus", "1"].into_iter().map(ToString::to_string)).is_err());
    }
}
