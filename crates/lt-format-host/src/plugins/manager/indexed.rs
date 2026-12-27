//! Installing what the plugin index lists (RFC 176): a package is
//! downloaded and unpacked beside the install target, and only the copy that
//! is installed is checked against the index entry.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use super::{
    ManagerError, PluginManager, check_install_support, clear_leftover, install_supported,
    remove_package,
};
use crate::plugins::index::{IndexEntry, PackageSource};
use crate::plugins::stage::unpack;

impl IndexEntry {
    /// Whether [`PluginManager::install_indexed`] can install this entry
    /// here: it is for this host's API, and of a kind this host installs.
    #[must_use]
    pub fn installs_here(&self) -> bool {
        self.loads_here() && install_supported(self.kind)
    }
}

impl PluginManager {
    /// The entry the session's index lists for `id`, if this host can load
    /// it.
    fn installable(&self, id: &str) -> Result<IndexEntry, ManagerError> {
        let index = self.index.as_ref().ok_or(ManagerError::NoIndex)?;
        let entry = index
            .entry(id)
            .ok_or_else(|| ManagerError::NotInIndex(format!("the index does not list {id}")))?;
        if !entry.loads_here() {
            return Err(ManagerError::NotInIndex(format!(
                "the index lists {id} for another Leafturn API"
            )));
        }
        Ok(entry.clone())
    }

    /// Installs the plugin folder `staged` as the plugin the index lists for
    /// `id`. The copy about to be installed is checked, not `staged`, which
    /// could change between a check and the copy: its provider ID, version,
    /// kind and API, its payload's hash and size, and its request must all
    /// equal the entry's. Like any install, it runs nothing, and the plugin
    /// stays off until the user reviews it.
    ///
    /// # Errors
    ///
    /// [`ManagerError::NoIndex`], [`ManagerError::NotInIndex`], or the
    /// install failure.
    pub fn install_from_index(&mut self, id: &str, staged: &Path) -> Result<PathBuf, ManagerError> {
        let entry = self.installable(id)?;
        self.install_checked(staged, move |copy| {
            entry.matches(copy).map_err(ManagerError::NotInIndex)
        })
    }

    /// Downloads the package the index lists for `id` from `source`, unpacks
    /// it beside the install target and installs it with
    /// [`Self::install_from_index`]. The download and the unpacked folder
    /// are hidden from discovery and removed afterwards, whatever happens.
    ///
    /// # Errors
    ///
    /// As [`Self::install_from_index`], [`ManagerError::NoInstallRoot`], and
    /// [`ManagerError::Download`] when the package could not be downloaded
    /// or unpacked.
    pub fn install_indexed(
        &mut self,
        id: &str,
        source: &dyn PackageSource,
    ) -> Result<PathBuf, ManagerError> {
        let entry = self.installable(id)?;
        check_install_support(entry.kind)?;
        let root = self
            .config
            .roots
            .install_root()
            .ok_or(ManagerError::NoInstallRoot)?
            .path
            .clone();
        let failed = |error: io::Error| ManagerError::Install(error.to_string());
        fs::create_dir_all(&root).map_err(failed)?;
        // The provider ID is a checked reverse-DNS name, so these stay in
        // the root; a leading dot keeps discovery away from them.
        let archive = root.join(format!(".{id}.{}.download", std::process::id()));
        let staged = root.join(format!(".{id}.{}.staged", std::process::id()));
        clear_download(&archive)?;
        clear_leftover(&staged)?;
        let installed = download_to(&entry, source, &archive)
            .and_then(|()| {
                create_private_dir(&staged).map_err(failed)?;
                unpack(&archive, &entry, &staged).map_err(ManagerError::Download)
            })
            .and_then(|()| self.install_from_index(id, &staged));
        let _ = fs::remove_file(&archive);
        remove_package(&staged);
        installed
    }
}

/// Downloads `entry`'s package into a new file at `archive`, refusing more
/// than its package limit whatever the source does.
fn download_to(
    entry: &IndexEntry,
    source: &dyn PackageSource,
    archive: &Path,
) -> Result<(), ManagerError> {
    let failed = |error: io::Error| ManagerError::Install(error.to_string());
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut out = Capped {
        file: options.open(archive).map_err(failed)?,
        left: entry.package_limit(),
        over: false,
    };
    let fetched = source.download(entry, &mut out);
    if out.over {
        return Err(ManagerError::Download(format!(
            "the package is larger than {} bytes",
            entry.package_limit()
        )));
    }
    fetched.map_err(ManagerError::Download)?;
    out.flush().map_err(failed)
}

/// Removes a download an earlier process with this ID left at `path`: a
/// file or a link. Anything else stays, and the install stops.
fn clear_download(path: &Path) -> Result<(), ManagerError> {
    if fs::symlink_metadata(path).is_ok_and(|metadata| !metadata.is_dir()) {
        let _ = fs::remove_file(path);
    }
    if fs::symlink_metadata(path).is_ok() {
        return Err(ManagerError::Install(format!(
            "{} is in the way; move it first",
            path.display()
        )));
    }
    Ok(())
}

/// Creates the new directory `dir`, private to the user on Unix.
fn create_private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;

        fs::DirBuilder::new().mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    fs::create_dir(dir)
}

/// A file that takes at most `left` more bytes. A write past that fails and
/// is remembered, so a source that ignores the failure is still refused.
struct Capped {
    file: fs::File,
    left: u64,
    over: bool,
}

impl Write for Capped {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() as u64 > self.left {
            self.over = true;
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "the package is larger than its index entry allows",
            ));
        }
        let written = self.file.write(buf)?;
        self.left -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use crate::plugins::index::tests::entry_json;
    use crate::plugins::testing::{TestKey, index_json};
    use crate::plugins::{Loader, PayloadHash, PluginKind, TrustStore, verify_index};

    #[test]
    fn an_entry_installs_here_only_for_this_api_and_a_kind_this_host_installs() {
        let key = TestKey::new(41);
        let mut trust = TrustStore::default();
        trust.add_index_key("Test", &key.public(), 1).unwrap();
        let wasm = entry_json("org.example.wasm", PayloadHash::of(b"wasm"));
        let future = wasm
            .replace("org.example.wasm", "org.example.future")
            .replace(r#""api": "1.0""#, r#""api": "9.0""#);
        let native = wasm
            .replace("org.example.wasm", "org.example.native")
            .replace(r#""kind": "wasm""#, r#""kind": "native""#)
            .replace(
                r#""media": ["still"]"#,
                r#""media": ["still"], "capabilities": ["fd"]"#,
            );
        let json = index_json(1, &[wasm, future, native]);
        let index =
            verify_index(json.as_bytes(), &key.sign(json.as_bytes()), &trust, None).unwrap();
        let installs: Vec<_> = index
            .entries
            .iter()
            .map(|entry| (entry.kind, entry.installs_here()))
            .collect();
        assert_eq!(
            installs,
            [
                (PluginKind::Wasm, true),
                (PluginKind::Wasm, false),
                (PluginKind::Native, Loader::supports_native_plugins()),
            ]
        );
    }
}
