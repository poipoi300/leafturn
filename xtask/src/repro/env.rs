//! The environment that makes a release build independent of where it runs.
//!
//! Profile settings that do not depend on a path (`codegen-units`, `lto`) live
//! in the workspace `Cargo.toml`. What a path decides lives here: rustc embeds
//! the checkout, the Cargo registry and the toolchain's absolute paths in
//! panic locations, debug records and symbol names, so each is remapped to a
//! fixed prefix.

use std::path::{Path, PathBuf};

/// The binaries a release ships and `repro-check` compares.
pub const RELEASE_BINS: [&str; 5] = [
    "lt-app",
    "lt-archive-worker",
    "lt-media-worker",
    "lt-svg-worker",
    "lt-wasm-worker",
];

/// What the checkout is remapped to.
pub const SOURCE_PREFIX: &str = "/leafturn";
/// What `CARGO_HOME` is remapped to.
pub const CARGO_PREFIX: &str = "/cargo";
/// What the toolchain sysroot is remapped to.
pub const SYSROOT_PREFIX: &str = "/rustup";
/// What a target directory outside the checkout is remapped to.
pub const TARGET_PREFIX: &str = "/target";

/// Variables a caller's shell or Cargo config could use to change codegen.
/// They are cleared so a build means the same thing on every machine.
/// `CONST_RANDOM_SEED` is cleared too: `cargo run` copies the invoking
/// workspace's `[env]` into xtask's environment, which would hand a
/// checkout without the seed a seed it does not carry.
const CLEARED: [&str; 5] = [
    "CONST_RANDOM_SEED",
    "RUSTFLAGS",
    "CARGO_BUILD_RUSTFLAGS",
    "RUSTC_WORKSPACE_WRAPPER",
    "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
];

/// The host a release is built on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    /// ELF linkers; the verified target.
    Linux,
    /// Mach-O; flags are the documented ones, not yet measured.
    MacOs,
    /// MSVC; flags are the documented ones, not yet measured.
    Windows,
}

impl Os {
    /// The operating system this binary runs on.
    pub fn host() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }

    /// The file name Cargo gives a binary.
    pub fn executable(self, name: &str) -> String {
        match self {
            Self::Windows => format!("{name}.exe"),
            _ => name.to_owned(),
        }
    }
}

/// The absolute paths one build can leak.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// The source checkout.
    pub root: PathBuf,
    /// `CARGO_HOME`, where registry sources are unpacked.
    pub cargo_home: PathBuf,
    /// The toolchain's sysroot.
    pub sysroot: PathBuf,
    /// Where Cargo writes the build.
    pub target_dir: PathBuf,
}

/// Flags and variables for one reproducible build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildEnv {
    /// Arguments for rustc, for the crates and the build scripts alike.
    pub rustflags: Vec<String>,
    /// Variables to set.
    pub set: Vec<(&'static str, String)>,
    /// Variables to remove.
    pub unset: Vec<&'static str>,
}

impl BuildEnv {
    /// The flags as `CARGO_ENCODED_RUSTFLAGS` spells them: any byte may appear
    /// in a path, so the separator is the unit separator and not a space.
    pub fn encoded_rustflags(&self) -> String {
        self.rustflags.join("\u{1f}")
    }

    /// The flags as `RUSTFLAGS` spells them, formatted for `$GITHUB_ENV` (not shell `eval`).
    /// `None` when a flag holds whitespace or shell-special characters (`$`, `` ` ``, `'`, `"`).
    pub fn plain_rustflags(&self) -> Option<String> {
        if self.rustflags.iter().any(|flag| {
            flag.contains(|c: char| c.is_whitespace() || matches!(c, '$' | '`' | '\'' | '"'))
        }) {
            return None;
        }
        Some(self.rustflags.join(" "))
    }
}

fn push_remap(rustflags: &mut Vec<String>, from: &Path, to: &str, os: Os) {
    let raw = from.display().to_string();
    rustflags.push(format!("--remap-path-prefix={raw}={to}"));
    if os == Os::Windows && raw.contains('\\') {
        let slashed = raw.replace('\\', "/");
        rustflags.push(format!("--remap-path-prefix={slashed}={to}"));
    }
}

/// The environment for building `layout` on `os` with timestamps pinned to `epoch`.
pub fn build_env(layout: &Layout, os: Os, epoch: u64) -> BuildEnv {
    let mut rustflags = Vec::new();
    push_remap(&mut rustflags, &layout.root, SOURCE_PREFIX, os);
    push_remap(&mut rustflags, &layout.cargo_home, CARGO_PREFIX, os);
    push_remap(&mut rustflags, &layout.sysroot, SYSROOT_PREFIX, os);
    // Inside the checkout the first mapping already covers it.
    if !layout.target_dir.starts_with(&layout.root) {
        push_remap(&mut rustflags, &layout.target_dir, TARGET_PREFIX, os);
    }
    let mut set = vec![
        ("CARGO_INCREMENTAL", "0".to_owned()),
        ("SOURCE_DATE_EPOCH", epoch.to_string()),
        ("TZ", "UTC".to_owned()),
        ("LC_ALL", "C".to_owned()),
        // sccache and friends are tested separately; the reference build runs rustc directly.
        ("RUSTC_WRAPPER", String::new()),
        ("CARGO_BUILD_RUSTC_WRAPPER", String::new()),
    ];
    match os {
        // The linker's build-id is a hash of the output, so it needs no flag.
        Os::Linux => {}
        Os::MacOs => set.push(("ZERO_AR_DATE", "1".to_owned())),
        // /Brepro replaces the link timestamp with a hash of the output.
        Os::Windows => {
            rustflags.push("-Clink-arg=/Brepro".to_owned());
        }
    }
    BuildEnv {
        rustflags,
        set,
        unset: CLEARED.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(root: &str, target: &str) -> Layout {
        Layout {
            root: root.into(),
            cargo_home: "/home/dev/.cargo".into(),
            sysroot: "/home/dev/.rustup/toolchains/1.100.0".into(),
            target_dir: target.into(),
        }
    }

    #[test]
    fn every_host_path_is_remapped_to_a_fixed_prefix() {
        let env = build_env(&layout("/work/a", "/work/a/target"), Os::Linux, 7);
        assert_eq!(
            env.rustflags,
            [
                "--remap-path-prefix=/work/a=/leafturn",
                "--remap-path-prefix=/home/dev/.cargo=/cargo",
                "--remap-path-prefix=/home/dev/.rustup/toolchains/1.100.0=/rustup",
            ]
        );
    }

    #[test]
    fn the_flags_do_not_depend_on_the_checkout_path_length() {
        let short = build_env(&layout("/w/a", "/w/a/target"), Os::Linux, 7);
        let long = build_env(
            &layout("/work/much-longer/a", "/work/much-longer/a/target"),
            Os::Linux,
            7,
        );
        let strip = |env: &BuildEnv| -> Vec<String> {
            env.rustflags
                .iter()
                .map(|flag| flag.rsplit_once('=').unwrap().1.to_owned())
                .collect()
        };
        assert_eq!(strip(&short), strip(&long));
        assert_eq!(short.set, long.set);
    }

    #[test]
    fn a_target_directory_outside_the_checkout_gets_its_own_mapping() {
        let env = build_env(&layout("/work/a", "/work/out"), Os::Linux, 7);
        assert_eq!(
            env.rustflags.last().unwrap(),
            "--remap-path-prefix=/work/out=/target"
        );
    }

    #[test]
    fn timestamps_locale_and_wrappers_are_pinned_and_flag_sources_cleared() {
        let env = build_env(&layout("/work/a", "/work/a/t"), Os::Linux, 1_700_000_000);
        for expected in [
            ("CARGO_INCREMENTAL", "0"),
            ("SOURCE_DATE_EPOCH", "1700000000"),
            ("TZ", "UTC"),
            ("LC_ALL", "C"),
            ("RUSTC_WRAPPER", ""),
            ("CARGO_BUILD_RUSTC_WRAPPER", ""),
        ] {
            assert!(
                env.set.contains(&(expected.0, expected.1.to_owned())),
                "{expected:?}"
            );
        }
        assert!(env.unset.contains(&"RUSTFLAGS"));
        assert!(env.unset.contains(&"RUSTC_WORKSPACE_WRAPPER"));
        assert!(env.unset.contains(&"CONST_RANDOM_SEED"));
    }

    #[test]
    fn linkers_that_stamp_outputs_are_told_not_to() {
        let at = |os| build_env(&layout("/work/a", "/work/a/t"), os, 7);
        assert!(
            at(Os::Windows)
                .rustflags
                .contains(&"-Clink-arg=/Brepro".to_owned())
        );
        assert!(
            at(Os::MacOs)
                .set
                .contains(&("ZERO_AR_DATE", "1".to_owned()))
        );
        assert_eq!(at(Os::Linux).rustflags.len(), 3);
    }

    #[test]
    fn flag_spellings_survive_paths_or_refuse_them() {
        let env = build_env(&layout("/work/a", "/work/a/t"), Os::Linux, 7);
        assert_eq!(env.encoded_rustflags().matches('\u{1f}').count(), 2);
        assert!(
            env.plain_rustflags()
                .unwrap()
                .starts_with("--remap-path-prefix=/work/a=/leafturn --")
        );
        let spaced = build_env(
            &layout("/work/my checkout", "/work/my checkout/t"),
            Os::Linux,
            7,
        );
        assert_eq!(spaced.plain_rustflags(), None);
        assert!(spaced.encoded_rustflags().contains("my checkout"));
        for special in ["/work/$HOME", "/work/`id`", "/work/a'b", "/work/a\"b"] {
            let env = build_env(&layout(special, &format!("{special}/t")), Os::Linux, 7);
            assert_eq!(env.plain_rustflags(), None, "{special}");
        }
    }

    #[test]
    fn windows_remaps_both_backslash_and_slash_spellings() {
        let win = Layout {
            root: r"C:\work\a".into(),
            cargo_home: r"C:\Users\dev\.cargo".into(),
            sysroot: r"C:\Users\dev\.rustup\toolchains\1.100.0".into(),
            target_dir: r"C:\work\a\target".into(),
        };
        let env = build_env(&win, Os::Windows, 7);
        assert!(
            env.rustflags
                .contains(&r"--remap-path-prefix=C:\work\a=/leafturn".to_owned())
        );
        assert!(
            env.rustflags
                .contains(&"--remap-path-prefix=C:/work/a=/leafturn".to_owned())
        );
        assert!(
            env.rustflags
                .contains(&"--remap-path-prefix=C:/Users/dev/.cargo=/cargo".to_owned())
        );
        assert!(env.rustflags.contains(
            &"--remap-path-prefix=C:/Users/dev/.rustup/toolchains/1.100.0=/rustup".to_owned()
        ));
    }

    #[test]
    fn executables_carry_the_host_suffix() {
        assert_eq!(Os::Windows.executable("lt-app"), "lt-app.exe");
        assert_eq!(Os::Linux.executable("lt-app"), "lt-app");
        assert_eq!(Os::MacOs.executable("lt-app"), "lt-app");
        assert!(matches!(Os::host(), Os::Linux | Os::MacOs | Os::Windows));
    }
}
