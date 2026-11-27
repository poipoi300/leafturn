//! A deterministic gzip-compressed ustar writer, and a reader that refuses
//! anything a release tarball never holds.
//!
//! The release holds only directories and regular files under one root
//! directory, so the reader rejects links, device nodes, extended headers,
//! absolute paths, `.`, `..`, empty segments, drive colons and backslashes
//! instead of trusting an extractor to.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::Path;

use flate2::Compression;
use flate2::GzBuilder;
use flate2::read::GzDecoder;

const BLOCK: usize = 512;
/// GNU tar pads an archive to a 10 KiB record; some readers expect it.
const RECORD: usize = 20 * BLOCK;
const NAME: usize = 100;
const PREFIX: usize = 155;
const DIRECTORY_MODE: u32 = 0o755;

/// What one archive member is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
}

/// One archive member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The member's path, `/`-separated, without a trailing slash.
    pub path: String,
    /// The permission bits.
    pub mode: u32,
    /// File or directory.
    pub kind: Kind,
    /// The contents; empty for a directory.
    pub data: Vec<u8>,
}

/// Why an archive could not be written or read.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TarError {
    /// A path that does not fit a ustar header.
    #[error("{0}: path is too long for a ustar header")]
    PathTooLong(String),
    /// A path that could escape the extraction directory.
    #[error("{0}: unsafe member path")]
    UnsafePath(String),
    /// A member type a release never holds.
    #[error("{path}: member type {kind:?} is not a regular file or directory")]
    Type {
        /// The member.
        path: String,
        /// Its ustar type flag.
        kind: char,
    },
    /// A header whose checksum or number fields are wrong.
    #[error("corrupt header at byte {0}")]
    Corrupt(usize),
    /// The archive ends inside a member or before its end marker.
    #[error("archive ends early")]
    Truncated,
    /// A number too large for its ustar header field.
    #[error("{path}: {field} {value} does not fit a ustar header")]
    TooLarge {
        /// The member.
        path: String,
        /// The header field.
        field: &'static str,
        /// The value.
        value: u64,
    },
    /// The same path appears twice.
    #[error("{0}: appears twice")]
    Duplicate(String),
    /// The gzip stream is damaged.
    #[error("gzip: {0}")]
    Gzip(String),
}

/// Writes `files` (path, mode, contents) under the directory `root` as a
/// gzip-compressed ustar archive. Every parent directory gets its own member,
/// members are sorted by path, owners are root and every time is `mtime`, so
/// the same inputs always give the same bytes.
pub fn write(
    root: &str,
    files: &[(String, u32, Vec<u8>)],
    mtime: u64,
) -> Result<Vec<u8>, TarError> {
    let mut directories = BTreeSet::from([root.to_owned()]);
    for (path, _, _) in files {
        let mut parent = Path::new(path).parent();
        while let Some(directory) = parent.filter(|p| !p.as_os_str().is_empty()) {
            directories.insert(format!("{root}/{}", slashed(directory)));
            parent = directory.parent();
        }
    }
    let mut members: Vec<(String, Kind, u32, &[u8])> = directories
        .iter()
        .map(|path| (format!("{path}/"), Kind::Directory, DIRECTORY_MODE, &[][..]))
        .collect();
    members.extend(
        files
            .iter()
            .map(|(path, mode, data)| (format!("{root}/{path}"), Kind::File, *mode, &data[..])),
    );
    members.sort_by(|a, b| a.0.cmp(&b.0));
    let mut tar = Vec::new();
    for (path, kind, mode, data) in members {
        tar.extend_from_slice(&header(&path, kind, mode, data.len(), mtime)?);
        tar.extend_from_slice(data);
        tar.resize(tar.len().next_multiple_of(BLOCK), 0);
    }
    tar.resize(tar.len() + 2 * BLOCK, 0);
    tar.resize(tar.len().next_multiple_of(RECORD), 0);
    let mut encoder = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::best());
    encoder
        .write_all(&tar)
        .and_then(|()| encoder.finish())
        .map_err(|error| TarError::Gzip(error.to_string()))
}

fn slashed(path: &Path) -> String {
    path.components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn header(
    path: &str,
    kind: Kind,
    mode: u32,
    size: usize,
    mtime: u64,
) -> Result<[u8; BLOCK], TarError> {
    let (prefix, name) = split(path).ok_or_else(|| TarError::PathTooLong(path.to_owned()))?;
    let mut block = [0u8; BLOCK];
    block[..name.len()].copy_from_slice(name.as_bytes());
    for (range, field, value) in [
        (100..108, "mode", u64::from(mode)),
        (108..116, "uid", 0),
        (116..124, "gid", 0),
        (124..136, "size", size as u64),
        (136..148, "mtime", mtime),
    ] {
        octal(&mut block[range], value).ok_or_else(|| TarError::TooLarge {
            path: path.to_owned(),
            field,
            value,
        })?;
    }
    block[156] = match kind {
        Kind::File => b'0',
        Kind::Directory => b'5',
    };
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    block[265..269].copy_from_slice(b"root");
    block[297..301].copy_from_slice(b"root");
    block[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    let sum = checksum(&block);
    block[148..154].copy_from_slice(format!("{sum:06o}").as_bytes());
    block[154] = 0;
    block[155] = b' ';
    Ok(block)
}

/// Splits a path into ustar's prefix and name fields, at a `/`.
fn split(path: &str) -> Option<(&str, &str)> {
    if path.len() <= NAME {
        return Some(("", path));
    }
    path.char_indices()
        .filter(|&(at, c)| {
            c == '/' && at <= PREFIX && path.len() - at - 1 <= NAME && at + 1 < path.len()
        })
        .map(|(at, _)| (&path[..at], &path[at + 1..]))
        .next_back()
}

/// Writes `value` as zero-padded octal digits and a NUL terminator, or
/// returns `None` when it needs more digits than the field holds.
fn octal(field: &mut [u8], value: u64) -> Option<()> {
    let width = field.len() - 1;
    let digits = format!("{value:0width$o}");
    if digits.len() > width {
        return None;
    }
    field[..width].copy_from_slice(digits.as_bytes());
    field[width] = 0;
    Some(())
}

/// The header checksum: the byte sum with the checksum field read as spaces.
fn checksum(block: &[u8; BLOCK]) -> u64 {
    block
        .iter()
        .enumerate()
        .map(|(at, &byte)| {
            if (148..156).contains(&at) {
                32
            } else {
                u64::from(byte)
            }
        })
        .sum()
}

fn parse_octal(field: &[u8], offset: usize) -> Result<u64, TarError> {
    let text = field
        .iter()
        .take_while(|&&byte| byte != 0)
        .map(|&byte| char::from(byte))
        .collect::<String>();
    let text = text.trim();
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).map_err(|_| TarError::Corrupt(offset))
}

fn text(field: &[u8]) -> String {
    let end = field
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

/// Whether `path` stays inside the directory it is extracted to and names
/// one file on every system: plain `/`-separated segments, none empty, `.`
/// or `..`, and no backslash or colon a Windows extractor would read as a
/// separator or a drive.
fn safe(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':'])
        && path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// Reads a gzip-compressed ustar archive written by [`write`] or any tool
/// that keeps to regular files and directories.
pub fn read(bytes: &[u8]) -> Result<Vec<Entry>, TarError> {
    let mut tar = Vec::new();
    GzDecoder::new(bytes)
        .read_to_end(&mut tar)
        .map_err(|error| TarError::Gzip(error.to_string()))?;
    let mut entries = Vec::new();
    let mut seen = BTreeSet::new();
    let mut offset = 0;
    loop {
        let block: &[u8; BLOCK] = tar
            .get(offset..offset + BLOCK)
            .and_then(|block| block.try_into().ok())
            .ok_or(TarError::Truncated)?;
        if block.iter().all(|&byte| byte == 0) {
            return Ok(entries);
        }
        if parse_octal(&block[148..156], offset)? != checksum(block) {
            return Err(TarError::Corrupt(offset));
        }
        let prefix = text(&block[345..500]);
        let name = text(&block[..100]);
        let full = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let kind = match block[156] {
            b'0' | 0 => Kind::File,
            b'5' => Kind::Directory,
            other => {
                return Err(TarError::Type {
                    path: full,
                    kind: char::from(other),
                });
            }
        };
        // Only a directory may end in one `/`; any other empty segment is refused.
        let path = match kind {
            Kind::Directory => full.strip_suffix('/').unwrap_or(&full).to_owned(),
            Kind::File => full,
        };
        if !safe(&path) {
            return Err(TarError::UnsafePath(path));
        }
        let mode = u32::try_from(parse_octal(&block[100..108], offset)?)
            .map_err(|_| TarError::Corrupt(offset))?;
        let size = usize::try_from(parse_octal(&block[124..136], offset)?)
            .map_err(|_| TarError::Corrupt(offset))?;
        let start = offset + BLOCK;
        let data = tar
            .get(start..start + size)
            .ok_or(TarError::Truncated)?
            .to_vec();
        if !seen.insert(path.clone()) {
            return Err(TarError::Duplicate(path));
        }
        entries.push(Entry {
            path,
            mode,
            kind,
            data: if kind == Kind::File { data } else { Vec::new() },
        });
        offset = start + size.next_multiple_of(BLOCK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Vec<(String, u32, Vec<u8>)> {
        vec![
            ("bin/tool".to_owned(), 0o755, b"#!/bin/sh\n".to_vec()),
            ("share/doc/readme".to_owned(), 0o644, b"hello".to_vec()),
        ]
    }

    #[test]
    fn written_archives_read_back_with_parent_directories_in_order() {
        let bytes = write("pkg-1", &files(), 1_700_000_000).unwrap();
        assert_eq!(
            bytes,
            write("pkg-1", &files(), 1_700_000_000).unwrap(),
            "deterministic"
        );
        let entries = read(&bytes).unwrap();
        let listing: Vec<_> = entries
            .iter()
            .map(|e| (e.path.as_str(), e.kind, e.mode))
            .collect();
        assert_eq!(
            listing,
            [
                ("pkg-1", Kind::Directory, 0o755),
                ("pkg-1/bin", Kind::Directory, 0o755),
                ("pkg-1/bin/tool", Kind::File, 0o755),
                ("pkg-1/share", Kind::Directory, 0o755),
                ("pkg-1/share/doc", Kind::Directory, 0o755),
                ("pkg-1/share/doc/readme", Kind::File, 0o644),
            ]
        );
        assert_eq!(entries[5].data, b"hello");
    }

    #[test]
    fn numbers_too_large_for_their_field_are_refused_not_truncated() {
        let millis = 1_764_000_000_000;
        assert_eq!(
            write("r", &files(), millis),
            Err(TarError::TooLarge {
                path: "r/".to_owned(),
                field: "mtime",
                value: millis,
            })
        );
        let mut field = [0u8; 8];
        assert_eq!(octal(&mut field, 0o7_777_777), Some(()));
        assert_eq!(&field, b"7777777\0");
        assert_eq!(octal(&mut field, 0o10_000_000), None);
    }

    #[test]
    fn long_paths_use_the_prefix_field_and_overlong_ones_are_refused() {
        let deep = format!("{}/{}/{}", "d".repeat(60), "e".repeat(60), "f".repeat(90));
        let bytes = write("r", &[(deep.clone(), 0o644, vec![1])], 0).unwrap();
        assert_eq!(
            read(&bytes).unwrap().last().unwrap().path,
            format!("r/{deep}")
        );
        let overlong = "x".repeat(101);
        assert_eq!(
            write("r", &[(overlong.clone(), 0o644, vec![])], 0),
            Err(TarError::PathTooLong(format!("r/{overlong}")))
        );
    }

    fn raw(path: &str, kind: u8, size: usize, data: &[u8]) -> Vec<u8> {
        let mut block = header(path, Kind::File, 0o644, size, 0).unwrap();
        block[156] = kind;
        block[148..156].copy_from_slice(b"        ");
        let sum = checksum(&block);
        block[148..154].copy_from_slice(format!("{sum:06o}").as_bytes());
        block[154] = 0;
        let mut tar = block.to_vec();
        tar.extend_from_slice(data);
        tar.resize(tar.len().next_multiple_of(BLOCK), 0);
        tar
    }

    fn gzip(tar: &[u8]) -> Vec<u8> {
        let mut encoder = GzBuilder::new().write(Vec::new(), Compression::fast());
        encoder.write_all(tar).unwrap();
        encoder.finish().unwrap()
    }

    fn ended(mut tar: Vec<u8>) -> Vec<u8> {
        tar.resize(tar.len() + 2 * BLOCK, 0);
        gzip(&tar)
    }

    #[test]
    fn links_escapes_duplicates_and_damage_are_refused() {
        assert_eq!(
            read(&ended(raw("r/link", b'2', 0, &[]))),
            Err(TarError::Type {
                path: "r/link".to_owned(),
                kind: '2'
            })
        );
        for path in [
            "r/../etc/passwd",
            "/etc/passwd",
            "r\\x",
            "./r",
            "r/./a",
            "r//a",
            "a:b",
            "r/a/",
        ] {
            assert_eq!(
                read(&ended(raw(path, b'0', 0, &[]))),
                Err(TarError::UnsafePath(path.to_owned())),
                "{path}"
            );
        }
        let mut twice = raw("r/a", b'0', 1, b"x");
        twice.extend(raw("r/a", b'0', 1, b"y"));
        assert_eq!(
            read(&ended(twice)),
            Err(TarError::Duplicate("r/a".to_owned()))
        );
        let mut corrupt = raw("r/a", b'0', 1, b"x");
        corrupt[0] = b'q';
        assert_eq!(read(&ended(corrupt)), Err(TarError::Corrupt(0)));
        let mut bad_size = raw("r/a", b'0', 0, &[]);
        bad_size[124..136].copy_from_slice(b"9999999999\0\0");
        let sum = checksum(bad_size[..BLOCK].try_into().unwrap());
        bad_size[148..154].copy_from_slice(format!("{sum:06o}").as_bytes());
        assert_eq!(read(&ended(bad_size)), Err(TarError::Corrupt(0)));
        assert_eq!(
            read(&gzip(&raw("r/a", b'0', 4096, b"x"))),
            Err(TarError::Truncated)
        );
        assert_eq!(read(&gzip(&[])), Err(TarError::Truncated));
        assert!(matches!(read(b"not gzip"), Err(TarError::Gzip(_))));
    }

    #[test]
    fn an_old_style_file_flag_and_blank_numbers_read_as_a_file() {
        let mut tar = raw("r/a", 0, 0, &[]);
        tar[108..116].copy_from_slice(b"       \0");
        let sum = checksum(tar[..BLOCK].try_into().unwrap());
        tar[148..154].copy_from_slice(format!("{sum:06o}").as_bytes());
        let entries = read(&ended(tar)).unwrap();
        assert_eq!(entries[0].kind, Kind::File);
    }
}
