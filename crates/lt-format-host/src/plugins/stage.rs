//! Unpacks a downloaded plugin package (RFC 176): a ZIP whose root holds
//! the package's files.
//!
//! Only the manifest, the payload it names, the license and the signature
//! are written, each as a new regular file and within its cap. A member is
//! read to its end, so its CRC-32 and length are checked. Everything else in
//! the archive, such as a folder or a README, is ignored, as discovery
//! ignores everything else in a plugin directory.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

use lt_provider_zip::ZipIndex;
use lt_source::FileSource;

use super::discovery::{MAX_LICENSE_BYTES, MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES};
use super::index::IndexEntry;
use super::manifest::{LICENSE_FILE, MANIFEST_FILE, Manifest, SIGNATURE_FILE};

/// The memory the archive's directory may take: a package holds a few
/// files, so a larger directory is not one.
const INDEX_BUDGET: usize = 1 << 20;

/// Writes the package files in the ZIP at `archive` into the empty
/// directory `into`. The payload must be exactly the size `entry` lists;
/// whether it and the rest match the entry is the install's to check.
///
/// # Errors
///
/// What makes the archive unusable as `entry`'s package.
pub(crate) fn unpack(archive: &Path, entry: &IndexEntry, into: &Path) -> Result<(), String> {
    let source = FileSource::open(archive).map_err(|error| error.to_string())?;
    let index = ZipIndex::open(&source, INDEX_BUDGET)
        .map_err(|error| format!("the package is not a ZIP archive: {error}"))?;
    let extract = |name: &str, fits: &dyn Fn(u64) -> Result<(), String>| {
        let mut members = index
            .iter()
            .filter(|view| view.entry.name == name.as_bytes());
        let Some(member) = members.next() else {
            return Ok(false);
        };
        if members.next().is_some() {
            return Err(format!("the package holds {name} twice"));
        }
        fits(member.entry.uncompressed_size)?;
        let failed =
            |error: &dyn std::fmt::Display| format!("{name} could not be unpacked: {error}");
        let mut reader = index
            .open_member(&source, member.ordinal)
            .map_err(|error| failed(&error))?;
        let mut file = create(&into.join(name)).map_err(|error| failed(&error))?;
        // The reader stops at the size the directory declared, and checks
        // the CRC-32 once the member ends.
        io::copy(&mut reader, &mut file).map_err(|error| failed(&error))?;
        Ok(true)
    };
    let within = |name: &'static str, cap: u64| {
        move |size: u64| {
            if size > cap {
                Err(format!("{name} in the package is larger than {cap} bytes"))
            } else {
                Ok(())
            }
        }
    };
    let required = |found: bool, name: &str| {
        if found {
            Ok(())
        } else {
            Err(format!("the package has no {name}"))
        }
    };
    required(
        extract(MANIFEST_FILE, &within(MANIFEST_FILE, MAX_MANIFEST_BYTES))?,
        MANIFEST_FILE,
    )?;
    let manifest = std::fs::read_to_string(into.join(MANIFEST_FILE))
        .map_err(|error| format!("{MANIFEST_FILE} could not be read: {error}"))?;
    let payload = Manifest::parse(&manifest)
        .map_err(|error| format!("{MANIFEST_FILE}: {error}"))?
        .payload;
    let exact = |size: u64| {
        if size == entry.size {
            Ok(())
        } else {
            Err(format!(
                "the package's payload is {size} bytes, and the index lists {}",
                entry.size
            ))
        }
    };
    required(extract(&payload, &exact)?, &payload)?;
    required(
        extract(LICENSE_FILE, &within(LICENSE_FILE, MAX_LICENSE_BYTES))?,
        LICENSE_FILE,
    )?;
    extract(SIGNATURE_FILE, &within(SIGNATURE_FILE, MAX_SIGNATURE_BYTES))?;
    Ok(())
}

/// Creates `path` as a new file private to the user, so a name that
/// differs only in case from one already written fails instead of
/// overwriting it on a case-insensitive file system.
fn create(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::PathBuf;

    use lt_provider_zip::builder::{MemberSpec, Storage, Zip64, ZipBuilder};

    use super::*;
    use crate::plugins::PayloadHash;
    use crate::plugins::index::tests::{entry_json, index_json};
    use crate::plugins::index::verify_index;
    use crate::plugins::manifest::tests::wasm_manifest;
    use crate::plugins::testing::TestKey;
    use crate::plugins::trust::{KeyOrigin, TrustStore};

    /// A ZIP of `members` at `path`, deflated where asked.
    pub(crate) fn zip(path: &Path, members: &[(&str, &[u8], Storage)]) {
        let mut builder = ZipBuilder::new(File::create(path).unwrap());
        for (name, bytes, storage) in members {
            let spec = MemberSpec {
                storage: *storage,
                ..MemberSpec::stored(name.as_bytes())
            };
            builder.add(spec, bytes).unwrap();
        }
        builder.finish(b"", Zip64::Auto).unwrap();
    }

    /// The members of a Wasm plugin package for `id`.
    pub(crate) fn package(id: &str, payload: &[u8]) -> Vec<(String, Vec<u8>)> {
        vec![
            (
                MANIFEST_FILE.into(),
                wasm_manifest(id, "plugin.wasm").into_bytes(),
            ),
            ("plugin.wasm".into(), payload.to_vec()),
            (LICENSE_FILE.into(), b"MIT License\n".to_vec()),
        ]
    }

    /// The index entry for `id` whose payload is `payload`, 7 bytes long.
    pub(crate) fn entry(id: &str, payload: &[u8]) -> IndexEntry {
        let key = TestKey::new(7);
        let json = index_json(1, &[entry_json(id, PayloadHash::of(payload))]);
        let mut trust = TrustStore::default();
        trust
            .add("Index", &key.public(), KeyOrigin::Bundled)
            .unwrap();
        verify_index(json.as_bytes(), &key.sign(json.as_bytes()), &trust, None)
            .unwrap()
            .entries
            .remove(0)
    }

    struct Case {
        dir: tempfile::TempDir,
    }

    impl Case {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }

        fn unpack(&self, members: &[(&str, &[u8], Storage)]) -> Result<Vec<String>, String> {
            let archive = self.dir.path().join("package.zip");
            zip(&archive, members);
            let into = self.dir.path().join("staged");
            let _ = fs::remove_dir_all(&into);
            fs::create_dir(&into).unwrap();
            unpack(&archive, &entry("org.example.a", b"payload"), &into)?;
            let mut names: Vec<String> = fs::read_dir(&into)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            Ok(names)
        }

        fn staged(&self, name: &str) -> PathBuf {
            self.dir.path().join("staged").join(name)
        }
    }

    fn members(package: &[(String, Vec<u8>)]) -> Vec<(&str, &[u8], Storage)> {
        package
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice(), Storage::Deflated))
            .collect()
    }

    #[test]
    fn only_the_package_files_at_the_root_are_written() {
        let case = Case::new();
        let package = package("org.example.a", b"payload");
        let mut all = members(&package);
        all.extend([
            ("README.md", b"read me".as_slice(), Storage::Stored),
            ("docs/", b"".as_slice(), Storage::Stored),
            (
                "nested/leafturn-plugin.toml",
                b"x".as_slice(),
                Storage::Stored,
            ),
            ("../escape", b"x".as_slice(), Storage::Stored),
            (
                "leafturn-plugin.toml.minisig",
                b"sig".as_slice(),
                Storage::Stored,
            ),
        ]);
        assert_eq!(
            case.unpack(&all).unwrap(),
            [LICENSE_FILE, MANIFEST_FILE, SIGNATURE_FILE, "plugin.wasm"]
        );
        assert_eq!(fs::read(case.staged("plugin.wasm")).unwrap(), b"payload");
        assert_eq!(fs::read(case.staged(SIGNATURE_FILE)).unwrap(), b"sig");
        assert!(!case.dir.path().join("escape").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(case.staged("plugin.wasm"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_package_without_a_required_file_is_refused() {
        let case = Case::new();
        let package = package("org.example.a", b"payload");
        let all = members(&package);
        for (missing, name) in [(0, MANIFEST_FILE), (1, "plugin.wasm"), (2, LICENSE_FILE)] {
            let mut some = all.clone();
            some.remove(missing);
            assert_eq!(
                case.unpack(&some),
                Err(format!("the package has no {name}"))
            );
        }
    }

    #[test]
    fn sizes_are_checked_before_anything_is_read() {
        let case = Case::new();
        let package = package("org.example.a", b"payload");
        let mut longer = members(&package);
        longer[1].1 = b"payload!";
        assert_eq!(
            case.unpack(&longer),
            Err("the package's payload is 8 bytes, and the index lists 7".into())
        );
        let big_license = vec![b'x'; usize::try_from(MAX_LICENSE_BYTES).unwrap() + 1];
        let mut licensed = members(&package);
        licensed[2].1 = &big_license;
        assert_eq!(
            case.unpack(&licensed),
            Err(format!(
                "LICENSE in the package is larger than {MAX_LICENSE_BYTES} bytes"
            ))
        );
        let big_signature = vec![b'x'; usize::try_from(MAX_SIGNATURE_BYTES).unwrap() + 1];
        let mut signed = members(&package);
        signed.push((SIGNATURE_FILE, &big_signature, Storage::Deflated));
        assert!(case.unpack(&signed).unwrap_err().contains("larger than"));
        let big_manifest = vec![b'#'; usize::try_from(MAX_MANIFEST_BYTES).unwrap() + 1];
        let mut manifest = members(&package);
        manifest[0].1 = &big_manifest;
        assert!(
            case.unpack(&manifest)
                .unwrap_err()
                .starts_with("leafturn-plugin.toml in the package is larger")
        );
    }

    #[test]
    fn a_name_twice_an_invalid_manifest_or_a_non_zip_is_refused() {
        let case = Case::new();
        let package = package("org.example.a", b"payload");
        let mut twice = members(&package);
        twice.push((LICENSE_FILE, b"again", Storage::Stored));
        assert_eq!(
            case.unpack(&twice),
            Err("the package holds LICENSE twice".into())
        );
        let mut invalid = members(&package);
        invalid[0].1 = b"schema = 2";
        assert!(
            case.unpack(&invalid)
                .unwrap_err()
                .starts_with("leafturn-plugin.toml: ")
        );
        let archive = case.dir.path().join("not.zip");
        fs::write(&archive, b"not a zip").unwrap();
        let entry = entry("org.example.a", b"payload");
        assert!(
            unpack(&archive, &entry, case.dir.path())
                .unwrap_err()
                .starts_with("the package is not a ZIP archive")
        );
        assert!(unpack(&case.dir.path().join("absent.zip"), &entry, case.dir.path()).is_err());
    }

    #[test]
    fn a_damaged_member_or_a_name_taken_in_the_folder_is_refused() {
        let case = Case::new();
        let package = package("org.example.a", b"payload");
        let stored: Vec<_> = package
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice(), Storage::Stored))
            .collect();
        let archive = case.dir.path().join("package.zip");
        zip(&archive, &stored);
        let entry = entry("org.example.a", b"payload");
        // Flip a bit of the stored payload, so its CRC-32 fails.
        let mut bytes = fs::read(&archive).unwrap();
        // The stored payload follows its local header's name.
        let at = bytes
            .windows(18)
            .position(|window| window == b"plugin.wasmpayload")
            .expect("the payload is stored as is");
        bytes[at + 11] ^= 1;
        let damaged = case.dir.path().join("damaged.zip");
        fs::write(&damaged, &bytes).unwrap();
        let into = case.dir.path().join("into");
        fs::create_dir(&into).unwrap();
        let error = unpack(&damaged, &entry, &into).unwrap_err();
        assert!(
            error.starts_with("plugin.wasm could not be unpacked: "),
            "{error}"
        );
        // A file already in the folder is never overwritten.
        let taken = case.dir.path().join("taken");
        fs::create_dir(&taken).unwrap();
        fs::write(taken.join(MANIFEST_FILE), "mine").unwrap();
        let error = unpack(&archive, &entry, &taken).unwrap_err();
        assert!(
            error.starts_with("leafturn-plugin.toml could not be unpacked: "),
            "{error}"
        );
        assert_eq!(fs::read(taken.join(MANIFEST_FILE)).unwrap(), b"mine");
    }
}
