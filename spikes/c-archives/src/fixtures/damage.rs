//! Damaged and hostile variants of a healthy archive.

use super::hostname;
use std::io;
use std::path::Path;

/// One way to break an archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Damage {
    /// Keep the first `n` bytes.
    Truncate(usize),
    /// Drop the last `n` bytes.
    DropTail(usize),
    /// XOR one byte with 0xFF.
    FlipByte(usize),
    /// Overwrite four bytes with a little-endian value.
    SetU32 {
        /// Offset of the first byte to overwrite.
        at: usize,
        /// The value to store.
        value: u32,
    },
    /// Overwrite two bytes with a little-endian value.
    SetU16 {
        /// Offset of the first byte to overwrite.
        at: usize,
        /// The value to store.
        value: u16,
    },
}

/// Applies `damage` to a copy of `bytes`.
///
/// # Panics
///
/// If the damage addresses bytes outside `bytes`; a fixture author asked for
/// something the archive does not contain.
pub fn apply(bytes: &[u8], damage: Damage) -> Vec<u8> {
    let mut out = bytes.to_vec();
    match damage {
        Damage::Truncate(keep) => out.truncate(keep),
        Damage::DropTail(count) => out.truncate(bytes.len() - count),
        Damage::FlipByte(at) => out[at] ^= 0xFF,
        Damage::SetU32 { at, value } => out[at..at + 4].copy_from_slice(&value.to_le_bytes()),
        Damage::SetU16 { at, value } => out[at..at + 2].copy_from_slice(&value.to_le_bytes()),
    }
    out
}

/// A named damaged archive.
#[derive(Clone, Debug)]
pub struct DamagedCase {
    /// File stem, for example `eocd-cut`.
    pub id: &'static str,
    /// What the damage models.
    pub meaning: &'static str,
    /// The damaged bytes.
    pub bytes: Vec<u8>,
}

/// Damaged variants of a ZIP whose central directory starts at `directory`
/// and whose first member's data starts at `first_data`.
pub fn zip_cases(healthy: &[u8], directory: usize, first_data: usize) -> Vec<DamagedCase> {
    let eocd = healthy.len() - 22;
    vec![
        DamagedCase {
            id: "empty",
            meaning: "zero-length file",
            bytes: Vec::new(),
        },
        DamagedCase {
            id: "eocd-cut",
            meaning: "download stopped inside the end record",
            bytes: apply(healthy, Damage::DropTail(10)),
        },
        DamagedCase {
            id: "half",
            meaning: "download stopped half way: no directory at all",
            bytes: apply(healthy, Damage::Truncate(healthy.len() / 2)),
        },
        DamagedCase {
            id: "directory-cut",
            meaning: "directory present but its tail and the end record are missing",
            bytes: apply(healthy, Damage::Truncate(directory + 60)),
        },
        DamagedCase {
            id: "count-bomb",
            meaning: "end record claims 65534 entries in a few bytes of directory",
            bytes: apply(
                &apply(
                    healthy,
                    Damage::SetU16 {
                        at: eocd + 10,
                        value: 65_534,
                    },
                ),
                Damage::SetU16 {
                    at: eocd + 8,
                    value: 65_534,
                },
            ),
        },
        DamagedCase {
            id: "directory-offset-bad",
            meaning: "directory offset points past the end of the file",
            bytes: apply(
                healthy,
                Damage::SetU32 {
                    at: eocd + 16,
                    value: u32::MAX - 1,
                },
            ),
        },
        DamagedCase {
            id: "local-offset-bad",
            meaning: "first entry's local header offset points past the end of the file",
            bytes: apply(
                healthy,
                Damage::SetU32 {
                    at: directory + 42,
                    value: u32::MAX - 1,
                },
            ),
        },
        DamagedCase {
            id: "size-bomb",
            meaning: "first entry claims 4 GiB - 2 of stored data in a small file",
            bytes: apply(
                &apply(
                    healthy,
                    Damage::SetU32 {
                        at: directory + 20,
                        value: u32::MAX - 1,
                    },
                ),
                Damage::SetU32 {
                    at: directory + 24,
                    value: u32::MAX - 1,
                },
            ),
        },
        DamagedCase {
            id: "name-length-bomb",
            meaning: "first entry's name length runs past the directory",
            bytes: apply(
                healthy,
                Damage::SetU16 {
                    at: directory + 28,
                    value: 65_535,
                },
            ),
        },
        DamagedCase {
            id: "data-flip",
            meaning: "one flipped byte inside the first member's data",
            bytes: apply(healthy, Damage::FlipByte(first_data + 1)),
        },
        DamagedCase {
            id: "signature-flip",
            meaning: "first directory entry signature destroyed",
            bytes: apply(healthy, Damage::FlipByte(directory)),
        },
    ]
}

/// Damaged variants of a 7z archive (`header_at` is where the end header starts).
pub fn seven_z_cases(healthy: &[u8], header_at: usize) -> Vec<DamagedCase> {
    vec![
        DamagedCase {
            id: "empty",
            meaning: "zero-length file",
            bytes: Vec::new(),
        },
        DamagedCase {
            id: "signature-cut",
            meaning: "only 20 bytes arrived",
            bytes: apply(healthy, Damage::Truncate(20)),
        },
        DamagedCase {
            id: "header-cut",
            meaning: "download stopped inside the end header",
            bytes: apply(healthy, Damage::Truncate(header_at + 8)),
        },
        DamagedCase {
            id: "tail-cut",
            meaning: "last 100 bytes missing: the end header is gone",
            bytes: apply(healthy, Damage::DropTail(100)),
        },
        DamagedCase {
            id: "start-header-crc",
            meaning: "start header checksum flipped",
            bytes: apply(healthy, Damage::FlipByte(8)),
        },
        DamagedCase {
            id: "packed-flip",
            meaning: "one flipped byte in the packed stream",
            bytes: apply(healthy, Damage::FlipByte(200)),
        },
        DamagedCase {
            id: "header-flip",
            meaning: "one flipped byte in the end header",
            bytes: apply(healthy, Damage::FlipByte(header_at + 4)),
        },
    ]
}

/// Writes each case as `<dir>/<id>.<extension>`.
///
/// # Errors
///
/// Any IO error from writing a file, or an `InvalidInput` error when an id or
/// the extension makes a name Windows would refuse; nothing is written then.
pub fn write_cases(dir: &Path, extension: &str, cases: &[DamagedCase]) -> io::Result<()> {
    let paths = cases
        .iter()
        .map(|case| hostname::join(dir, &format!("{}.{extension}", case.id)))
        .collect::<io::Result<Vec<_>>>()?;
    for (case, path) in cases.iter().zip(paths) {
        std::fs::write(path, &case.bytes)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::manifest::testing::ScratchDir;
    use super::*;

    #[test]
    fn each_damage_changes_exactly_what_it_says() {
        let bytes = [1_u8, 2, 3, 4, 5, 6];
        assert_eq!(apply(&bytes, Damage::Truncate(2)), [1, 2]);
        assert_eq!(apply(&bytes, Damage::DropTail(2)), [1, 2, 3, 4]);
        assert_eq!(apply(&bytes, Damage::FlipByte(0)), [254, 2, 3, 4, 5, 6]);
        assert_eq!(
            apply(
                &bytes,
                Damage::SetU32 {
                    at: 1,
                    value: 0x0A0B_0C0D
                }
            ),
            [1, 0x0D, 0x0C, 0x0B, 0x0A, 6]
        );
        assert_eq!(
            apply(
                &bytes,
                Damage::SetU16 {
                    at: 4,
                    value: 0x0102
                }
            ),
            [1, 2, 3, 4, 2, 1]
        );
    }

    #[test]
    fn zip_cases_have_unique_ids_and_all_differ_from_the_healthy_archive() {
        let healthy = vec![7_u8; 400];
        let cases = zip_cases(&healthy, 100, 40);
        let mut ids: Vec<_> = cases.iter().map(|case| case.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), cases.len());
        assert!(cases.iter().all(|case| case.bytes != healthy));
    }

    #[test]
    fn seven_z_cases_have_unique_ids_and_all_differ_from_the_healthy_archive() {
        let healthy = vec![7_u8; 400];
        let cases = seven_z_cases(&healthy, 300);
        let mut ids: Vec<_> = cases.iter().map(|case| case.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), cases.len());
        assert!(cases.iter().all(|case| case.bytes != healthy));
    }

    #[test]
    fn a_case_id_that_windows_would_reject_stops_the_whole_write() {
        let dir = ScratchDir::new("damage-windows");
        let case = |id| DamagedCase {
            id,
            meaning: "test",
            bytes: vec![1],
        };
        for bad in ["aux", "nul", "com1", "bad?", "a:b"] {
            let cases = [case("fine"), case(bad)];
            let error = write_cases(dir.path(), "zip", &cases).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{bad}");
            assert!(error.to_string().contains(bad), "{error}");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{bad}");
        }
        let error = write_cases(dir.path(), "", &[case("fine")]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "id then a dot");
    }

    #[test]
    fn cases_are_written_under_their_ids() {
        let dir = ScratchDir::new("damage");
        let cases = seven_z_cases(&[1; 400], 300);
        write_cases(dir.path(), "7z", &cases).unwrap();
        for case in &cases {
            let written = std::fs::read(dir.path().join(format!("{}.7z", case.id))).unwrap();
            assert_eq!(written, case.bytes);
        }
    }
}
