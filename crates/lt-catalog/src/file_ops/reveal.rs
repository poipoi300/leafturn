//! The commands that show a file selected in the platform's file manager.
//! They are built here and run by the app, never by this crate.

use std::{ffi::OsString, path::Path, process::Command};

use percent_encoding::percent_encode;

use super::PATH_KEEPS;

/// Which file manager to ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Desktop {
    /// A FreeDesktop.org desktop: the `org.freedesktop.FileManager1` D-Bus
    /// service, or else `xdg-open` on the folder.
    FreeDesktop,
    /// macOS Finder.
    MacOs,
    /// Windows Explorer.
    Windows,
}

impl Desktop {
    /// The desktop this program was built for.
    #[must_use]
    pub const fn current() -> Self {
        #[cfg(windows)]
        let desktop = Self::Windows;
        #[cfg(target_vendor = "apple")]
        let desktop = Self::MacOs;
        #[cfg(not(any(windows, target_vendor = "apple")))]
        let desktop = Self::FreeDesktop;
        desktop
    }
}

/// One argument of a reveal command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevealArgument {
    /// An argument the platform quotes as usual.
    Plain(OsString),
    /// Command-line text passed as written, for Explorer's own parser.
    Verbatim(OsString),
}

/// A program and its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevealCommand {
    /// The program to run.
    pub program: OsString,
    /// Its arguments, in order.
    pub arguments: Vec<RevealArgument>,
}

impl RevealCommand {
    fn new(program: &str, arguments: impl IntoIterator<Item = RevealArgument>) -> Self {
        Self {
            program: program.into(),
            arguments: arguments.into_iter().collect(),
        }
    }

    /// The process to start. Verbatim text is passed unquoted on Windows,
    /// the only platform whose commands use it.
    #[must_use]
    pub fn to_command(&self) -> Command {
        let mut command = Command::new(&self.program);
        for argument in &self.arguments {
            match argument {
                RevealArgument::Plain(text) => {
                    command.arg(text);
                }
                #[cfg(windows)]
                RevealArgument::Verbatim(text) => {
                    std::os::windows::process::CommandExt::raw_arg(&mut command, text);
                }
                #[cfg(not(windows))]
                RevealArgument::Verbatim(text) => {
                    command.arg(text);
                }
            }
        }
        command
    }
}

fn plain(text: impl Into<OsString>) -> RevealArgument {
    RevealArgument::Plain(text.into())
}

/// The commands that show `path` selected, best first. When one fails to
/// start or exits unsuccessfully, the next is tried. A FreeDesktop.org
/// desktop without the file manager service opens the folder instead.
/// Explorer exits with 1 even when it shows the file, so its exit status
/// says nothing; it is the only command Windows has.
/// `path` is absolute, as every path the catalog keeps is: a relative one
/// could begin with `-` and be read as an option.
#[must_use]
pub fn reveal_commands(path: &Path, desktop: Desktop) -> Vec<RevealCommand> {
    match desktop {
        Desktop::FreeDesktop => {
            let mut array = OsString::from("array:string:file://");
            array.push(percent_encode(&path_bytes(path), PATH_KEEPS).to_string());
            let folder = path.parent().unwrap_or(path);
            vec![
                RevealCommand::new(
                    "dbus-send",
                    [
                        plain("--session"),
                        plain("--print-reply"),
                        plain("--dest=org.freedesktop.FileManager1"),
                        plain("--type=method_call"),
                        plain("/org/freedesktop/FileManager1"),
                        plain("org.freedesktop.FileManager1.ShowItems"),
                        plain(array),
                        plain("string:"),
                    ],
                ),
                RevealCommand::new("xdg-open", [plain(folder)]),
            ]
        }
        Desktop::MacOs => vec![RevealCommand::new("open", [plain("-R"), plain(path)])],
        Desktop::Windows => {
            let mut select = OsString::from("/select,\"");
            select.push(path);
            select.push("\"");
            vec![RevealCommand::new(
                "explorer.exe",
                [RevealArgument::Verbatim(select)],
            )]
        }
    }
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> std::borrow::Cow<'_, [u8]> {
    use std::os::unix::ffi::OsStrExt as _;

    std::borrow::Cow::Borrowed(path.as_os_str().as_bytes())
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> std::borrow::Cow<'_, [u8]> {
    std::borrow::Cow::Owned(path.to_string_lossy().into_owned().into_bytes())
}
