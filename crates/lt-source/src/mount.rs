//! Whether an open file lives on a network mount, which makes distant reads cost round trips.

use crate::byte_source::SeekClass;
use std::fs::File;

/// The access pattern a file on this mount is cheapest under.
///
/// A failed probe reads as a local file: the guess only costs speed, and a
/// wrong `Sequential` would shrink the read slots of a healthy disk.
pub(crate) fn seek_class_of(file: &File) -> SeekClass {
    if on_network_mount(file) {
        SeekClass::Sequential
    } else {
        SeekClass::Random
    }
}

/// Linux `f_type` values (`linux/magic.h`) of network and remote-userspace
/// filesystems: NFS, SMB, SMB2, CIFS, Ceph, AFS, 9P and FUSE. Every FUSE
/// mount counts, since sshfs, rclone and gvfs are remote; a local FUSE disk
/// loses read slots, which only costs speed.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn is_network_filesystem_type(f_type: u64) -> bool {
    const NFS: u64 = 0x6969;
    const SMB: u64 = 0x517B;
    const SMB2: u64 = 0xFE53_4D42;
    const CIFS: u64 = 0xFF53_4D42;
    const CEPH: u64 = 0x00C3_6400;
    const AFS: u64 = 0x5346_414F;
    const V9FS: u64 = 0x0102_1997;
    const FUSE: u64 = 0x6573_5546;
    matches!(f_type, NFS | SMB | SMB2 | CIFS | CEPH | AFS | V9FS | FUSE)
}

#[cfg(target_os = "linux")]
fn on_network_mount(file: &File) -> bool {
    // `f_type` is signed on some targets; magic numbers fit in the low 32 bits.
    rustix::fs::fstatfs(file).is_ok_and(|stat| {
        u64::try_from(i128::from(stat.f_type) & 0xFFFF_FFFF).is_ok_and(is_network_filesystem_type)
    })
}

/// macOS reports `MNT_LOCAL` for every mount backed by a local device.
#[cfg(target_os = "macos")]
fn on_network_mount(file: &File) -> bool {
    rustix::fs::fstatfs(file).is_ok_and(|stat| u64::from(stat.f_flags) & 0x0000_1000 == 0)
}

/// A handle's final path names a network location as `\\?\UNC\server\share`,
/// or a drive letter that `GetDriveTypeW` reports as remote.
#[cfg(windows)]
fn on_network_mount(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_NAME_NORMALIZED, GetDriveTypeW, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
    };

    const DRIVE_REMOTE: u32 = 4;
    let mut path = vec![0_u16; 1024];
    // SAFETY: the handle is owned by `file` for the call, and the buffer length passed is its own.
    let written = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            u32::try_from(path.len()).unwrap_or(u32::MAX),
            FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
        )
    };
    let Some(path) = path.get(..written as usize).filter(|path| !path.is_empty()) else {
        return false;
    };
    let text = String::from_utf16_lossy(path);
    if text.starts_with(r"\\?\UNC\") {
        return true;
    }
    let Some(letter) = text
        .strip_prefix(r"\\?\")
        .filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
    else {
        return false;
    };
    let mut root: Vec<u16> = letter[..2].encode_utf16().collect();
    root.extend([u16::from(b'\\'), 0]);
    // SAFETY: `root` is NUL terminated.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn on_network_mount(_: &File) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_filesystems_are_told_from_disks() {
        for remote in [0x6969, 0x517B, 0xFE53_4D42, 0xFF53_4D42, 0x6573_5546] {
            assert!(is_network_filesystem_type(remote), "{remote:#x}");
        }
        // ext4, tmpfs, btrfs, xfs, ntfs3.
        for local in [0xEF53, 0x0102_1994, 0x9123_683E, 0x5846_5342, 0x7366_746E] {
            assert!(!is_network_filesystem_type(local), "{local:#x}");
        }
    }

    #[test]
    fn a_files_class_follows_the_type_of_its_filesystem() {
        let dir = std::env::temp_dir().join(format!("lt-source-mount-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("probe");
        std::fs::write(&path, b"x").unwrap();
        let file = File::open(&path).unwrap();
        let class = seek_class_of(&file);
        std::fs::remove_dir_all(&dir).unwrap();
        // The temp directory may itself be a network or FUSE mount, so the
        // class is checked against the filesystem rather than assumed local.
        #[cfg(target_os = "linux")]
        {
            let remote = rustix::fs::fstatfs(&file).is_ok_and(|stat| {
                u64::try_from(i128::from(stat.f_type) & 0xFFFF_FFFF)
                    .is_ok_and(is_network_filesystem_type)
            });
            assert_eq!(class == SeekClass::Sequential, remote);
        }
        #[cfg(not(target_os = "linux"))]
        assert!(matches!(class, SeekClass::Random | SeekClass::Sequential));
    }
}
