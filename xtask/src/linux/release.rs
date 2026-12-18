//! Building and verifying the signed Linux tarball.
//!
//! A release directory holds the tarball, `SHA256SUMS` listing it, and a
//! detached signature of each. Verification checks the signatures and the
//! checksums first and only then reads the tarball, member by member, against
//! the inventory: names, modes, licence notices and the desktop files.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

use super::gpg::{Fingerprint, Signer, Signing};
use super::tarball::{self, Kind};
use super::{Error, Inventory, io, read};
use crate::sha256;

/// The packages supplying the installed binaries and their third-party
/// notices. `lt-app` supplies `lt-app` and `lt-svg-worker`, and its tree
/// holds `lt-format-host`, whose `lt-wasm-worker` needs nothing more.
pub const NOTICE_PACKAGES: [&str; 2] = ["lt-app", "lt-archive-worker"];

/// What the tarball is built from besides the checked-in files.
#[derive(Debug, Clone, Copy)]
pub struct Inputs<'a> {
    /// The directory holding the built programs.
    pub bin_dir: &'a Path,
    /// The third-party notices.
    pub notices: &'a str,
    /// The modification time every member records.
    pub mtime: u64,
}

/// The bytes of each tarball member, by its path under the root.
fn contents(
    root: &Path,
    inventory: &Inventory,
    inputs: &Inputs<'_>,
) -> Result<Vec<(String, u32, Vec<u8>)>, Error> {
    inventory
        .tarball
        .files
        .iter()
        .map(|file| {
            let bytes = if let Some(program) = file.from.strip_prefix("build:") {
                let path = inputs.bin_dir.join(program);
                fs::read(&path).map_err(io(&path))?
            } else if file.from == "generated:third-party-notices" {
                inputs.notices.as_bytes().to_vec()
            } else if let Some(other) = file.from.strip_prefix("generated:") {
                return Err(Error::Usage(format!("no generator named `{other}`")));
            } else {
                let path = root.join(&file.from);
                fs::read(&path).map_err(io(&path))?
            };
            Ok((file.path.clone(), file.mode, bytes))
        })
        .collect()
}

/// Builds the tarball into `out`, lists it in the checksum file and signs
/// both with `signing`. Returns the file names written.
pub fn package(
    root: &Path,
    inventory: &Inventory,
    version: &str,
    inputs: &Inputs<'_>,
    out: &Path,
    signing: &dyn Signing,
) -> Result<Vec<String>, Error> {
    let files = contents(root, inventory, inputs)?;
    let bytes = tarball::write(&inventory.tarball_root(version), &files, inputs.mtime)?;
    fs::create_dir_all(out).map_err(io(out))?;
    let name = inventory.tarball_name(version);
    let checksums = &inventory.tarball.checksums;
    let suffix = &inventory.tarball.signature_suffix;
    let tarball_path = out.join(&name);
    fs::write(&tarball_path, &bytes).map_err(io(&tarball_path))?;
    let sums_path = out.join(checksums);
    fs::write(&sums_path, format!("{}  {name}\n", sha256(&bytes))).map_err(io(&sums_path))?;
    let mut written = vec![name.clone(), checksums.clone()];
    for signed in [&name, checksums] {
        let signature = format!("{signed}{suffix}");
        signing.sign(&out.join(signed), &out.join(&signature))?;
        written.push(signature);
    }
    Ok(written)
}

/// What a verified release holds.
#[derive(Debug)]
pub struct Report {
    /// The tarball's name and SHA-256.
    pub tarball: (String, String),
    /// Who signed each signed file.
    pub signers: BTreeMap<String, Signer>,
    /// Each member's path and mode.
    pub members: Vec<(String, u32)>,
    /// Where the release was installed, if it was.
    pub installed: Option<String>,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "sha256 {}  {}", self.tarball.1, self.tarball.0)?;
        for (file, signer) in &self.signers {
            writeln!(
                f,
                "good signature on {file} by {} (primary {})",
                signer.fingerprint, signer.primary
            )?;
        }
        for (path, mode) in &self.members {
            writeln!(f, "{mode:04o} {path}")?;
        }
        if let Some(prefix) = &self.installed {
            write!(f, "installed under {prefix}")?;
        }
        Ok(())
    }
}

/// Parses a `sha256sum` listing into file name and digest. A name listed
/// twice is refused, so a second digest cannot hide behind the first.
fn parse_checksums(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut listed = BTreeMap::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let (digest, name) = line
            .split_once("  ")
            .ok_or_else(|| format!("malformed line `{line}`"))?;
        let valid = digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
        if !valid {
            return Err(format!("malformed digest in `{line}`"));
        }
        if listed.insert(name.to_owned(), digest.to_owned()).is_some() {
            return Err(format!("{name} is listed twice"));
        }
    }
    Ok(listed)
}

/// Verifies the release in `dir` against the inventory: exactly the expected
/// files, good signatures by the key `fingerprint`, matching checksums,
/// and a tarball holding exactly the inventory's members with their modes,
/// with the checked-in files and licence notices unchanged. With `install`,
/// the tarball is then extracted into that new, empty prefix.
pub fn verify(
    root: &Path,
    inventory: &Inventory,
    version: &str,
    dir: &Path,
    signing: &dyn Signing,
    fingerprint: &Fingerprint,
    install: Option<&Path>,
) -> Result<Report, Error> {
    let name = inventory.tarball_name(version);
    let checksums = &inventory.tarball.checksums;
    let suffix = &inventory.tarball.signature_suffix;
    let expected = [
        name.clone(),
        format!("{name}{suffix}"),
        checksums.clone(),
        format!("{checksums}{suffix}"),
    ];
    let mut problems = Vec::new();
    let present: Vec<String> = fs::read_dir(dir)
        .map_err(io(dir))?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    for file in &present {
        if !expected.contains(file) {
            problems.push(format!("{file}: not part of a release"));
        }
    }
    for file in &expected {
        if !present.contains(file) {
            problems.push(format!("{file}: missing"));
        }
    }
    if !problems.is_empty() {
        return Err(Error::Invalid(problems));
    }

    let mut signers = BTreeMap::new();
    for signed in [&name, checksums] {
        let signature = dir.join(format!("{signed}{suffix}"));
        let signer = signing.verify(&signature, &dir.join(signed), fingerprint)?;
        signers.insert(signed.clone(), signer);
    }
    let listed = parse_checksums(&read(&dir.join(checksums))?).map_err(|message| Error::Parse {
        path: checksums.clone(),
        message,
    })?;
    let bytes = fs::read(dir.join(&name)).map_err(io(&dir.join(&name)))?;
    let digest = sha256(&bytes);
    match listed.get(&name) {
        Some(sum) if *sum == digest => {}
        Some(sum) => problems.push(format!(
            "{name}: sha256 is {digest}, {checksums} says {sum}"
        )),
        None => problems.push(format!("{checksums} does not list {name}")),
    }
    for other in listed.keys().filter(|listed| **listed != name) {
        problems.push(format!(
            "{checksums} lists {other}, which is not part of a release"
        ));
    }
    if !problems.is_empty() {
        return Err(Error::Invalid(problems));
    }

    let top = inventory.tarball_root(version);
    let entries = tarball::read(&bytes)?;
    let wanted: BTreeMap<String, &super::TarFile> = inventory
        .tarball
        .files
        .iter()
        .map(|file| (format!("{top}/{}", file.path), file))
        .collect();
    let mut members = Vec::new();
    for entry in &entries {
        members.push((entry.path.clone(), entry.mode));
        if entry.kind == Kind::Directory {
            let parent_of_wanted = wanted
                .keys()
                .any(|path| path.starts_with(&format!("{}/", entry.path)));
            if !parent_of_wanted || entry.mode != 0o755 {
                problems.push(format!(
                    "{}: unexpected directory or mode {:o}",
                    entry.path, entry.mode
                ));
            }
            continue;
        }
        let Some(file) = wanted.get(&entry.path) else {
            problems.push(format!("{}: not in {}", entry.path, super::INVENTORY_PATH));
            continue;
        };
        if entry.mode != file.mode {
            problems.push(format!(
                "{}: mode {:o}, inventory says {:o}",
                entry.path, entry.mode, file.mode
            ));
        }
        if entry.data.is_empty() {
            problems.push(format!("{}: empty", entry.path));
        }
        if !file.from.contains(':') {
            let source = root.join(&file.from);
            if fs::read(&source).map_err(io(&source))? != entry.data {
                problems.push(format!("{}: differs from {}", entry.path, file.from));
            }
        } else if file.notice
            && !String::from_utf8_lossy(&entry.data).starts_with("Third-party notices\n")
        {
            problems.push(format!("{}: not a third-party notice", entry.path));
        }
    }
    for path in wanted.keys() {
        if !entries.iter().any(|entry| entry.path == *path) {
            problems.push(format!("{path}: missing from the tarball"));
        }
    }
    if !problems.is_empty() {
        return Err(Error::Invalid(problems));
    }
    let installed = install
        .map(|prefix| extract(&entries, &top, prefix))
        .transpose()?;
    Ok(Report {
        tarball: (name, digest),
        signers,
        members,
        installed,
    })
}

/// Extracts the members under the directory `top` into the new, empty
/// directory `prefix`, giving files and directories their archive modes.
fn extract(entries: &[tarball::Entry], top: &str, prefix: &Path) -> Result<String, Error> {
    if prefix.exists() && fs::read_dir(prefix).map_err(io(prefix))?.next().is_some() {
        return Err(Error::Usage(format!("{} is not empty", prefix.display())));
    }
    let inside = format!("{top}/");
    for entry in entries {
        let path = if entry.path == top {
            prefix.to_path_buf()
        } else if let Some(relative) = entry.path.strip_prefix(&inside) {
            prefix.join(relative)
        } else {
            return Err(Error::Invalid(vec![format!(
                "{}: outside {top}",
                entry.path
            )]));
        };
        if entry.kind == Kind::Directory {
            fs::create_dir_all(&path).map_err(io(&path))?;
        } else {
            crate::write_file(&path, &entry.data).map_err(io(&path))?;
        }
        set_mode(&path, entry.mode)?;
    }
    Ok(prefix.display().to_string())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(io(path))
}

/// Windows has no permission bits to set; the archive's modes were checked.
#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<(), Error> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, kind: Kind, mode: u32) -> tarball::Entry {
        tarball::Entry {
            path: path.to_owned(),
            mode,
            kind,
            data: b"x".to_vec(),
        }
    }

    #[test]
    fn extraction_stays_inside_the_top_directory_and_creates_parents() {
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("prefix");
        let entries = [
            entry("top", Kind::Directory, 0o755),
            entry("top/share/doc/readme", Kind::File, 0o644),
        ];
        extract(&entries, "top", &prefix).unwrap();
        assert_eq!(fs::read(prefix.join("share/doc/readme")).unwrap(), b"x");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&prefix), 0o755);
            assert_eq!(mode(&prefix.join("share/doc/readme")), 0o644);
        }
        let sibling = [entry("topple/file", Kind::File, 0o644)];
        let refused = extract(&sibling, "top", &dir.path().join("other")).unwrap_err();
        assert!(
            refused.to_string().contains("topple/file: outside top"),
            "{refused}"
        );
    }

    #[test]
    fn checksum_lists_refuse_repeats_and_malformed_lines() {
        let digest = "a".repeat(64);
        assert_eq!(
            parse_checksums(&format!("{digest}  x\n\n{digest}  y\n"))
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            parse_checksums(&format!("{digest}  x\n{}  x\n", "b".repeat(64))),
            Err("x is listed twice".to_owned())
        );
        assert!(
            parse_checksums("no separator")
                .unwrap_err()
                .starts_with("malformed line")
        );
        assert!(
            parse_checksums(&format!("{}  x", "A".repeat(64)))
                .unwrap_err()
                .starts_with("malformed digest")
        );
    }
}
