//! The FreeDesktop.org trash (Trash specification 1.0).
//!
//! An object on the volume of the user's home trash, `$XDG_DATA_HOME/Trash`,
//! goes there and its record keeps its absolute path. An object on another
//! volume goes to that volume's `$topdir/.Trash/$uid`, when `$topdir/.Trash`
//! is a real directory with the sticky bit set, or else to
//! `$topdir/.Trash-$uid`, and its record keeps its path below `$topdir`.
//! Nothing is copied across volumes: a volume with no usable trash refuses.
//! A trash directory must be a real directory the user owns.
//!
//! The `.trashinfo` record is created first and exclusively, which reserves
//! the name, and the object is then renamed into `files` without replacing
//! anything. A taken name gains `.2`, `.3` and so on before its first dot,
//! as GIO numbers them, and a name too long for its record loses bytes from
//! its front.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Write as _},
    os::unix::{
        ffi::OsStrExt as _,
        fs::{DirBuilderExt as _, MetadataExt as _},
    },
    path::{Path, PathBuf},
};

use jiff::tz::TimeZone;
use percent_encoding::percent_encode;

use super::{FileError, PATH_KEEPS, Trash, io_at, rename_no_replace};
use crate::library::Timestamp;

/// The sticky bit a shared `$topdir/.Trash` must carry.
const STICKY: u32 = 0o1000;

/// The longest file name, in bytes, of the filesystems a trash lives on.
const NAME_MAX: usize = 255;

/// What a record's name adds to the name in `files`.
const INFO: &str = ".trashinfo";

/// One user's FreeDesktop.org trash.
#[derive(Clone, Debug)]
pub struct FreedesktopTrash {
    home: PathBuf,
    uid: u32,
    zone: TimeZone,
}

impl FreedesktopTrash {
    /// The trash of user `uid` whose data directory is `data_home`, with
    /// deletion dates written in `zone`.
    #[must_use]
    pub fn new(data_home: &Path, uid: u32, zone: TimeZone) -> Self {
        Self {
            home: data_home.join("Trash"),
            uid,
            zone,
        }
    }

    /// The trash of the user running this process, with deletion dates in
    /// the system's time zone.
    ///
    /// # Errors
    ///
    /// Returns [`FileError::NoTrash`] when the environment names no data
    /// directory.
    pub fn for_current_user() -> Result<Self, FileError> {
        Self::in_data_home(
            data_home(
                std::env::var_os("XDG_DATA_HOME").as_deref(),
                std::env::var_os("HOME").as_deref(),
            ),
            TimeZone::system(),
        )
    }

    /// The trash of the user running this process in `data_home`, if the
    /// environment named one.
    fn in_data_home(data_home: Option<PathBuf>, zone: TimeZone) -> Result<Self, FileError> {
        let data_home = data_home.ok_or_else(|| {
            FileError::NoTrash("neither XDG_DATA_HOME nor HOME names a data directory".into())
        })?;
        Ok(Self::new(
            &data_home,
            rustix::process::getuid().as_raw(),
            zone,
        ))
    }

    /// The home trash directory.
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.home
    }

    /// The trash directory for an object on `device`, and the path its
    /// record keeps.
    fn trash_for(&self, path: &Path, device: u64) -> Result<(PathBuf, PathBuf), FileError> {
        self.own_directory(&self.home).map_err(io_at(&self.home))?;
        if fs::metadata(&self.home).map_err(io_at(&self.home))?.dev() == device {
            return Ok((self.home.clone(), path.to_owned()));
        }
        let parent = path.parent().unwrap_or(path);
        let real = fs::canonicalize(parent).map_err(io_at(parent))?;
        // The object can be a mount point. Its parent is then another
        // volume, and a trash created there would not be on the object's
        // filesystem. Nothing is copied across volumes.
        if fs::metadata(&real).map_err(io_at(&real))?.dev() != device {
            return Err(FileError::NoTrash(format!(
                "{} is on another volume from {}, so there is no trash for it",
                path.display(),
                real.display()
            )));
        }
        let top = mount_point(&real, device).map_err(io_at(&real))?;
        let below = real
            .strip_prefix(&top)
            .expect("a mount point is an ancestor")
            .join(path.file_name().unwrap_or_default());
        Ok((self.volume_trash(&top)?, below))
    }

    /// The trash of the volume mounted at `top`.
    fn volume_trash(&self, top: &Path) -> Result<PathBuf, FileError> {
        let shared = top.join(".Trash");
        let usable = fs::symlink_metadata(&shared)
            .is_ok_and(|shared| shared.file_type().is_dir() && shared.mode() & STICKY != 0);
        if usable {
            let own = shared.join(self.uid.to_string());
            if self.own_directory(&own).is_ok() {
                return Ok(own);
            }
        }
        let own = top.join(format!(".Trash-{}", self.uid));
        self.own_directory(&own).map(|()| own).map_err(|error| {
            FileError::NoTrash(format!(
                "the volume at {} has no trash Leafturn can use: {error}",
                top.display()
            ))
        })
    }

    /// Makes `path` a directory only the user can enter, unless it already
    /// is one, and refuses a symbolic link or another user's directory.
    fn own_directory(&self, path: &Path) -> io::Result<()> {
        DirBuilder::new().recursive(true).mode(0o700).create(path)?;
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a trash directory may not be a symbolic link",
            ));
        }
        if metadata.uid() != self.uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the trash directory belongs to another user",
            ));
        }
        Ok(())
    }

    fn deletion_date(&self, deleted_at: Timestamp) -> Result<String, jiff::Error> {
        let instant = jiff::Timestamp::from_nanosecond(i128::from(deleted_at.0) * 100)?;
        Ok(self
            .zone
            .to_datetime(instant)
            .strftime("%Y-%m-%dT%H:%M:%S")
            .to_string())
    }
}

impl Trash for FreedesktopTrash {
    fn trash(&self, path: &Path, deleted_at: Timestamp) -> Result<PathBuf, FileError> {
        let base = path
            .file_name()
            .ok_or_else(|| FileError::InvalidName(path.as_os_str().to_owned()))?;
        let date = self
            .deletion_date(deleted_at)
            .map_err(|error| io_at(path)(io::Error::new(io::ErrorKind::InvalidInput, error)))?;
        let device = fs::symlink_metadata(path).map_err(io_at(path))?.dev();
        let (directory, recorded) = self.trash_for(path, device)?;
        let files = directory.join("files");
        let info = directory.join("info");
        for subdirectory in [&files, &info] {
            self.own_directory(subdirectory)
                .map_err(io_at(subdirectory))?;
        }
        let record = format!(
            "[Trash Info]\nPath={}\nDeletionDate={date}\n",
            percent_encode(recorded.as_os_str().as_bytes(), PATH_KEEPS),
        );
        let mut attempt = 0_u64;
        loop {
            attempt += 1;
            let name = trash_name(base, attempt);
            let mut info_name = name.clone();
            info_name.push(INFO);
            let info_file = info.join(info_name);
            let mut file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&info_file)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(io_at(&info_file)(error)),
            };
            let trashed = files.join(&name);
            let moved = file
                .write_all(record.as_bytes())
                .and_then(|()| file.sync_all())
                .and_then(|()| rename_no_replace(path, &trashed));
            match moved {
                Ok(()) => {
                    // The record, the renamed object and the name it left
                    // are durable only once their directories are.
                    for directory in [&info, &files, super::parent(path)] {
                        let _ = super::sync_directory(directory);
                    }
                    return Ok(trashed);
                }
                Err(error) => {
                    // A record of nothing is removed; the move's failure is
                    // the one to report.
                    let _ = fs::remove_file(&info_file);
                    if error.kind() != io::ErrorKind::AlreadyExists {
                        return Err(io_at(path)(error));
                    }
                }
            }
        }
    }
}

/// `$XDG_DATA_HOME`, or `$HOME/.local/share` when it is unset or relative,
/// as the XDG base directory specification asks.
fn data_home(xdg_data_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    let absolute =
        |value: Option<&OsStr>| value.map(PathBuf::from).filter(|path| path.is_absolute());
    absolute(xdg_data_home).or_else(|| absolute(home).map(|home| home.join(".local/share")))
}

/// The name of the `attempt`-th try at trashing `base`: after the first try
/// `.<attempt>` goes before the first dot, as GIO numbers names, and a name
/// whose record would not fit a file name loses bytes from its front,
/// keeping its extension and, for a Unicode name, whole characters. The
/// record keeps the full path.
fn trash_name(base: &OsStr, attempt: u64) -> OsString {
    let number = if attempt > 1 {
        format!(".{attempt}")
    } else {
        String::new()
    };
    let bytes = base.as_bytes();
    let mut start = bytes
        .len()
        .saturating_sub(NAME_MAX - INFO.len() - number.len());
    if let Ok(text) = std::str::from_utf8(bytes) {
        while !text.is_char_boundary(start) {
            start += 1;
        }
    }
    let kept = &bytes[start..];
    let dot = kept
        .iter()
        .position(|&byte| byte == b'.')
        .unwrap_or(kept.len());
    let mut name = OsString::from(OsStr::from_bytes(&kept[..dot]));
    name.push(number);
    name.push(OsStr::from_bytes(&kept[dot..]));
    name
}

/// The topmost directory from `directory` up that is still on `device`:
/// the volume's mount point.
fn mount_point(directory: &Path, device: u64) -> io::Result<PathBuf> {
    let mut top = directory.to_owned();
    while let Some(above) = top.parent() {
        if fs::metadata(above)?.dev() != device {
            break;
        }
        top = above.to_owned();
    }
    Ok(top)
}

#[cfg(test)]
mod tests;
