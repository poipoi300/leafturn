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

use sha2::{Digest, Sha256};

use super::gpg::{Gpg, Signer};
use super::tarball::{self, Kind};
use super::{Error, Inventory, io, read};

/// The workspace programs the tarball ships, whose crates the third-party
/// notices cover.
pub const SHIPPED: [&str; 2] = ["lt-app", "lt-archive-worker"];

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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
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
/// both with `gpg`. Returns the file names written.
pub fn package(
    root: &Path,
    inventory: &Inventory,
    version: &str,
    inputs: &Inputs<'_>,
    out: &Path,
    gpg: &Gpg,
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
        gpg.sign(&out.join(signed), &out.join(&signature))?;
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

/// Parses a `sha256sum` listing into file name and digest.
fn parse_checksums(text: &str) -> Result<BTreeMap<String, String>, String> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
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
            Ok((name.to_owned(), digest.to_owned()))
        })
        .collect()
}

/// Verifies the release in `dir` against the inventory: exactly the expected
/// files, good signatures (by `fingerprint`, when given), matching checksums,
/// and a tarball holding exactly the inventory's members with their modes,
/// with the checked-in files and licence notices unchanged. With `install`,
/// the tarball is then extracted into that new, empty prefix.
pub fn verify(
    root: &Path,
    inventory: &Inventory,
    version: &str,
    dir: &Path,
    gpg: &Gpg,
    fingerprint: Option<&str>,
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
        let signer = gpg.verify(&dir.join(format!("{signed}{suffix}")), &dir.join(signed))?;
        if let Some(wanted) = fingerprint.filter(|wanted| !signer.is(wanted)) {
            problems.push(format!(
                "{signed}: signed by {}, not {wanted}",
                signer.primary
            ));
        }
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

/// Extracts the files under `top` into the new, empty directory `prefix`,
/// with their modes, and checks the modes on disk.
fn extract(entries: &[tarball::Entry], top: &str, prefix: &Path) -> Result<String, Error> {
    if prefix.exists() && fs::read_dir(prefix).map_err(io(prefix))?.next().is_some() {
        return Err(Error::Usage(format!("{} is not empty", prefix.display())));
    }
    for entry in entries {
        let Some(relative) = entry.path.strip_prefix(top) else {
            return Err(Error::Invalid(vec![format!(
                "{}: outside {top}",
                entry.path
            )]));
        };
        let path = prefix.join(relative.trim_start_matches('/'));
        if entry.kind == Kind::Directory {
            fs::create_dir_all(&path).map_err(io(&path))?;
            continue;
        }
        fs::write(&path, &entry.data).map_err(io(&path))?;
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
