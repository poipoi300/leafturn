//! Where a profile keeps its files: the native per-user locations, or
//! everything beside the program in portable mode (PLAN §9).
//!
//! The layout is a pure function of an [`Environment`], so every platform's
//! rules are tested on every lane. A profile also names the directory its
//! running instance publishes its address in, so two profiles never hand
//! books to each other.

use std::path::{Path, PathBuf};

/// The product directory name under a user's configuration and data roots.
const DIRECTORY: &str = "Leafturn";
/// The lower-case form XDG data uses.
const XDG_DIRECTORY: &str = "leafturn";

/// Which operating system's layout to follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    /// XDG base directories.
    Linux,
    /// `~/Library/Application Support`.
    MacOs,
    /// `%APPDATA%`.
    Windows,
}

impl Os {
    /// The operating system this program was built for.
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }
}

/// Which profile a launch selected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProfileMode {
    /// The user's own configuration and data directories.
    #[default]
    Native,
    /// Everything beside the executable (`--portable`).
    Portable,
}

/// The facts a layout depends on, read once from the process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Environment {
    /// The layout to follow.
    pub os: Os,
    /// The user's home directory.
    pub home: Option<PathBuf>,
    /// `XDG_CONFIG_HOME`.
    pub xdg_config_home: Option<PathBuf>,
    /// `XDG_DATA_HOME`.
    pub xdg_data_home: Option<PathBuf>,
    /// `APPDATA`.
    pub app_data: Option<PathBuf>,
    /// The directory holding the executable.
    pub executable_directory: Option<PathBuf>,
}

impl Environment {
    /// Reads the process's environment.
    pub fn from_process() -> Self {
        let variable = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let home = if cfg!(windows) {
            variable("USERPROFILE")
        } else {
            variable("HOME")
        };
        Self {
            os: Os::current(),
            home,
            xdg_config_home: variable("XDG_CONFIG_HOME"),
            xdg_data_home: variable("XDG_DATA_HOME"),
            app_data: variable("APPDATA"),
            executable_directory: std::env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(Path::to_path_buf)),
        }
    }
}

/// Why a profile has no location.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    /// The environment names no place for the user's files.
    #[error("cannot find the user's configuration directory; set HOME, or pass --portable")]
    NoUserDirectory,
    /// The executable's own directory is unknown.
    #[error(
        "cannot find the directory holding the program, so --portable has nowhere to keep files"
    )]
    NoExecutableDirectory,
}

/// The directories one profile keeps its files in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    mode: ProfileMode,
    config: PathBuf,
    data: PathBuf,
}

impl Profile {
    /// The profile `mode` selects in `environment`.
    ///
    /// A relative `XDG_*` value is ignored, as the XDG specification asks.
    pub fn resolve(mode: ProfileMode, environment: &Environment) -> Result<Self, ProfileError> {
        let (config, data) = match mode {
            ProfileMode::Portable => {
                let beside = environment
                    .executable_directory
                    .clone()
                    .ok_or(ProfileError::NoExecutableDirectory)?;
                (beside.clone(), beside)
            }
            ProfileMode::Native => native(environment)?,
        };
        Ok(Self { mode, config, data })
    }

    /// Which kind of profile this is.
    pub fn mode(&self) -> ProfileMode {
        self.mode
    }

    /// Where `settings.toml` lives.
    pub fn settings_path(&self) -> PathBuf {
        self.config.join("settings.toml")
    }

    /// Where the library database lives.
    pub fn library_path(&self) -> PathBuf {
        self.data.join("library.sqlite")
    }

    /// Where the private thumbnail cache lives, beside the library and away
    /// from every OS thumbnail store.
    pub fn thumbnail_directory(&self) -> PathBuf {
        self.data.join("thumbnails")
    }

    /// The folder Leafturn reads `.luau` scripts from (RFC 0009).
    pub fn scripts_directory(&self) -> PathBuf {
        self.config.join("scripts")
    }

    /// Where the reviews of those scripts are saved.
    pub fn script_reviews_path(&self) -> PathBuf {
        self.config.join("script-reviews.json")
    }

    /// Where the running instance publishes how to reach it.
    pub fn instance_directory(&self) -> &Path {
        &self.config
    }
}

fn native(environment: &Environment) -> Result<(PathBuf, PathBuf), ProfileError> {
    let absolute = |path: &Option<PathBuf>| path.clone().filter(|path| path.is_absolute());
    let home = absolute(&environment.home);
    match environment.os {
        Os::Linux => {
            let config = absolute(&environment.xdg_config_home)
                .or_else(|| home.as_ref().map(|home| home.join(".config")));
            let data = absolute(&environment.xdg_data_home)
                .or_else(|| home.as_ref().map(|home| home.join(".local/share")));
            match (config, data) {
                (Some(config), Some(data)) => {
                    Ok((config.join(XDG_DIRECTORY), data.join(XDG_DIRECTORY)))
                }
                _ => Err(ProfileError::NoUserDirectory),
            }
        }
        Os::MacOs => {
            let both = home
                .ok_or(ProfileError::NoUserDirectory)?
                .join("Library/Application Support")
                .join(DIRECTORY);
            Ok((both.clone(), both))
        }
        Os::Windows => {
            let both = absolute(&environment.app_data)
                .ok_or(ProfileError::NoUserDirectory)?
                .join(DIRECTORY);
            Ok((both.clone(), both))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An absolute path on this platform: Windows wants a drive.
    fn at(path: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!("C:{path}"))
        } else {
            PathBuf::from(path)
        }
    }

    fn linux() -> Environment {
        Environment {
            os: Os::Linux,
            home: Some(at("/home/reader")),
            xdg_config_home: None,
            xdg_data_home: None,
            app_data: None,
            executable_directory: Some(at("/opt/leafturn")),
        }
    }

    fn resolve(mode: ProfileMode, environment: &Environment) -> Profile {
        Profile::resolve(mode, environment).unwrap()
    }

    #[test]
    fn linux_follows_the_xdg_directories_and_their_defaults() {
        let profile = resolve(ProfileMode::Native, &linux());
        assert_eq!(
            profile.settings_path(),
            at("/home/reader/.config/leafturn/settings.toml")
        );
        assert_eq!(
            profile.library_path(),
            at("/home/reader/.local/share/leafturn/library.sqlite")
        );
        let chosen = Environment {
            xdg_config_home: Some(at("/etc/xdg")),
            xdg_data_home: Some(at("/srv/data")),
            ..linux()
        };
        let profile = resolve(ProfileMode::Native, &chosen);
        assert_eq!(
            profile.settings_path(),
            at("/etc/xdg/leafturn/settings.toml")
        );
        assert_eq!(
            profile.library_path(),
            at("/srv/data/leafturn/library.sqlite")
        );
        assert_eq!(
            profile.thumbnail_directory(),
            at("/srv/data/leafturn/thumbnails")
        );
        assert_eq!(profile.instance_directory(), at("/etc/xdg/leafturn"));
        // Scripts and their reviews are configuration, beside the settings.
        assert_eq!(profile.scripts_directory(), at("/etc/xdg/leafturn/scripts"));
        assert_eq!(
            profile.script_reviews_path(),
            at("/etc/xdg/leafturn/script-reviews.json")
        );
    }

    #[test]
    fn a_relative_xdg_value_is_ignored() {
        let relative = Environment {
            xdg_config_home: Some(PathBuf::from("config")),
            ..linux()
        };
        assert_eq!(
            resolve(ProfileMode::Native, &relative).settings_path(),
            at("/home/reader/.config/leafturn/settings.toml")
        );
    }

    #[test]
    fn macos_and_windows_keep_both_files_under_one_directory() {
        let mac = Environment {
            os: Os::MacOs,
            ..linux()
        };
        let profile = resolve(ProfileMode::Native, &mac);
        assert_eq!(
            profile.settings_path(),
            at("/home/reader/Library/Application Support/Leafturn/settings.toml")
        );
        assert_eq!(
            profile.library_path(),
            at("/home/reader/Library/Application Support/Leafturn/library.sqlite")
        );
        let windows_root = at("/Users/reader/AppData/Roaming");
        let windows = Environment {
            os: Os::Windows,
            app_data: Some(windows_root.clone()),
            ..linux()
        };
        let profile = resolve(ProfileMode::Native, &windows);
        assert_eq!(
            profile.settings_path(),
            windows_root.join("Leafturn/settings.toml")
        );
    }

    #[test]
    fn portable_mode_keeps_everything_beside_the_program() {
        let profile = resolve(ProfileMode::Portable, &linux());
        assert_eq!(profile.mode(), ProfileMode::Portable);
        assert_eq!(profile.settings_path(), at("/opt/leafturn/settings.toml"));
        assert_eq!(profile.library_path(), at("/opt/leafturn/library.sqlite"));
        assert_eq!(
            profile.thumbnail_directory(),
            at("/opt/leafturn/thumbnails")
        );
        assert_eq!(profile.instance_directory(), at("/opt/leafturn"));
        assert_eq!(profile.scripts_directory(), at("/opt/leafturn/scripts"));
        // The two modes never share an instance.
        assert_ne!(
            profile.instance_directory(),
            resolve(ProfileMode::Native, &linux()).instance_directory()
        );
    }

    #[test]
    fn a_missing_location_is_reported_with_the_way_out() {
        let nowhere = Environment {
            home: None,
            executable_directory: None,
            ..linux()
        };
        assert_eq!(
            Profile::resolve(ProfileMode::Native, &nowhere),
            Err(ProfileError::NoUserDirectory)
        );
        assert_eq!(
            Profile::resolve(ProfileMode::Portable, &nowhere),
            Err(ProfileError::NoExecutableDirectory)
        );
        for os in [Os::MacOs, Os::Windows] {
            let environment = Environment {
                os,
                ..nowhere.clone()
            };
            assert_eq!(
                Profile::resolve(ProfileMode::Native, &environment),
                Err(ProfileError::NoUserDirectory)
            );
        }
        assert!(
            ProfileError::NoUserDirectory
                .to_string()
                .contains("--portable")
        );
    }

    #[test]
    fn the_process_environment_names_this_platform() {
        let environment = Environment::from_process();
        assert_eq!(environment.os, Os::current());
        assert!(environment.executable_directory.is_some());
    }
}
