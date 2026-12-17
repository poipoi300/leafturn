//! Reading the other pictures beside one the user chose, under a sandbox.
//!
//! Under Flatpak, a picture from outside the sandbox usually arrives through
//! the document portal (`$XDG_RUNTIME_DIR/doc/<id>/…`), in a synthetic folder
//! that is not the user's, so its siblings cannot be opened until the user
//! grants its folder (PLAN §10). A picture at a non-portal path whose folder
//! the sandbox can already list (for example through a `--filesystem`
//! override) opens with its folder directly. The program asks through
//! [`DirectoryPortal`], remembers what was granted for the run, and judges
//! every later open by whether the folder can still be listed, so a grant the
//! user later withdraws becomes a recoverable [`OpenError::GrantRevoked`] and
//! the next open asks again.
//!
//! The portal and the file system are traits, so the whole flow runs in tests
//! with no portal and no sandbox.

use std::{
    collections::BTreeSet,
    future::Future,
    io,
    path::{Component, Path, PathBuf},
    pin::Pin,
};
#[cfg(unix)]
use std::{ffi::OsString, os::unix::ffi::OsStringExt as _};

use crate::OpenError;

/// A future that borrows what it needs.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// What the program runs inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sandbox {
    /// No sandbox: the user's own file permissions decide.
    None,
    /// A Flatpak sandbox, where portals grant access.
    Flatpak,
}

impl Sandbox {
    /// Reads the sandbox from what Flatpak leaves behind: `/.flatpak-info`,
    /// and the `container` variable of its runtime.
    pub fn detect(flatpak_info_exists: bool, container: Option<&str>) -> Self {
        if flatpak_info_exists || container == Some("flatpak") {
            Self::Flatpak
        } else {
            Self::None
        }
    }

    /// The sandbox this process runs in.
    pub fn current() -> Self {
        Self::detect(
            Path::new("/.flatpak-info").exists(),
            std::env::var("container").ok().as_deref(),
        )
    }
}

/// The portal's folder picker failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PortalError(pub String);

/// The portal that asks the user for a folder.
pub trait DirectoryPortal {
    /// Asks the user to choose a folder, starting near `near`. `None` is a
    /// user who declined.
    fn choose_directory<'a>(
        &'a mut self,
        near: &'a Path,
    ) -> BoxFuture<'a, Result<Option<PathBuf>, PortalError>>;
}

/// The file system, as far as listing a folder and resolving its path are
/// concerned.
pub trait Access {
    /// Whether `directory` can be listed.
    fn list(&self, directory: &Path) -> io::Result<()>;

    /// Resolves `path` to its canonical form on the file system, following
    /// symbolic links.
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;
}

/// The real file system.
#[derive(Clone, Copy, Debug, Default)]
pub struct FileSystem;

impl Access for FileSystem {
    fn list(&self, directory: &Path) -> io::Result<()> {
        std::fs::read_dir(directory).map(drop)
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(path)
    }
}

/// What opening a picture with its siblings came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Siblings {
    /// The folder can be read: open it as a book.
    Folder(PathBuf),
    /// The user declined to grant the folder: the picture opens alone.
    Declined,
}

/// What the first half of finding a picture's folder found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Begin {
    /// The folder lists: open it.
    Folder(PathBuf),
    /// The sandbox hides the folder: ask the user to grant it.
    Ask {
        /// The folder to ask about.
        directory: PathBuf,
    },
}

/// One granted folder, snapshotted by both the normalized path the portal
/// returned and its canonical target at grant time.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Grant {
    lexical: PathBuf,
    canonical: PathBuf,
}

impl Grant {
    fn covers_lexical(&self, normalized: &Path) -> bool {
        normalized.starts_with(&self.lexical) || normalized.starts_with(&self.canonical)
    }
}

/// The folders the user granted during this run, together with the
/// document-portal roots that stay closed until granted.
///
/// [`Grants::default`] knows no portal root and fails closed under
/// [`Sandbox::Flatpak`] until a folder is granted. Use [`Grants::for_sandbox`]
/// or [`Grants::from_env`] inside a Flatpak session, and
/// [`Grants::with_runtime_dir`] in tests.
#[derive(Debug, Default)]
pub struct Grants {
    granted: BTreeSet<Grant>,
    portal_roots: BTreeSet<PathBuf>,
}

impl Grants {
    /// Initializes grants for `sandbox`: reads the Flatpak session's
    /// document-portal roots under [`Sandbox::Flatpak`], and touches neither
    /// the environment nor procfs outside a sandbox.
    pub fn for_sandbox(sandbox: Sandbox) -> Self {
        match sandbox {
            Sandbox::None => Self::default(),
            Sandbox::Flatpak => Self::from_env(),
        }
    }

    /// Reads the document-portal roots for this Flatpak session from
    /// `$XDG_RUNTIME_DIR` and, on Linux, `/proc/self/mountinfo`.
    pub fn from_env() -> Self {
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        #[cfg(target_os = "linux")]
        let mountinfo = std::fs::read("/proc/self/mountinfo").ok();
        #[cfg(not(target_os = "linux"))]
        let mountinfo: Option<Vec<u8>> = None;
        Self::from_parts(runtime_dir.as_deref(), mountinfo.as_deref())
    }

    /// Starts with no granted folders and the document-portal root under
    /// `runtime_dir` (`<runtime_dir>/doc`).
    pub fn with_runtime_dir(runtime_dir: impl AsRef<Path>) -> Self {
        Self::from_parts(Some(runtime_dir.as_ref()), None)
    }

    fn from_parts(runtime_dir: Option<&Path>, mountinfo: Option<&[u8]>) -> Self {
        let mut portal_roots = BTreeSet::new();
        if let Some(root) = runtime_dir.and_then(portal_root_from_runtime_dir) {
            portal_roots.insert(root);
        }
        if let Some(bytes) = mountinfo {
            portal_roots.extend(parse_mountinfo_portal_roots(bytes));
        }
        Self {
            granted: BTreeSet::new(),
            portal_roots,
        }
    }

    /// Whether a grant covers `directory`.
    pub fn covers(&self, directory: &Path) -> bool {
        let Some(normalized) = normalize_lexical(directory) else {
            return false;
        };
        self.granted
            .iter()
            .any(|grant| grant.covers_lexical(&normalized))
    }

    /// Whether `directory`, the folder of a picture opened on its own, opens
    /// as the book with it without asking.
    ///
    /// With no sandbox the file system decides. Under [`Sandbox::Flatpak`], a
    /// listable folder outside the document portal opens directly, while a
    /// document-portal path (or any path that cannot be proven outside the
    /// portal) opens only when a grant from this run covers both its lexical
    /// and canonical paths.
    pub fn opens_folder(&self, sandbox: Sandbox, access: &impl Access, directory: &Path) -> bool {
        sandbox == Sandbox::None
            || (access.list(directory).is_ok()
                && self.opens_listable_folder(sandbox, access, directory))
    }

    /// The first half of finding the folder that holds the picture `image`.
    ///
    /// A folder that lists is read directly outside a sandbox, or under
    /// Flatpak when it is outside the document portal or already granted. A
    /// listable document-portal folder that has not been granted asks for a
    /// grant. A folder that does not list and was granted before has had its
    /// grant revoked: the grant is forgotten and the error says to open the
    /// picture again. One that does not list and was never granted asks under
    /// a sandbox, and is reported as refused anywhere else. The caller asks
    /// the user and passes the answer to [`Grants::finish`], so no state is
    /// held while the user decides.
    pub fn begin(
        &mut self,
        sandbox: Sandbox,
        access: &impl Access,
        image: &Path,
    ) -> Result<Begin, OpenError> {
        let directory = image.parent().ok_or_else(|| OpenError::Unsupported {
            path: image.to_path_buf(),
        })?;
        let Err(refusal) = access.list(directory) else {
            if self.opens_listable_folder(sandbox, access, directory) {
                return Ok(Begin::Folder(directory.to_path_buf()));
            }
            return Ok(Begin::Ask {
                directory: directory.to_path_buf(),
            });
        };
        if self.revoke_covered(access, directory) {
            return Err(OpenError::GrantRevoked {
                directory: directory.to_path_buf(),
            });
        }
        if sandbox == Sandbox::None || !is_refusal(&refusal) {
            return Err(OpenError::from_io(directory, &refusal));
        }
        Ok(Begin::Ask {
            directory: directory.to_path_buf(),
        })
    }

    /// The second half: the user's `answer` to the question [`Grants::begin`]
    /// asked. A folder that does not hold the picture, broadens access across
    /// a portal root or filesystem root, or still cannot be listed although
    /// the portal agreed, is no grant.
    pub fn finish(
        &mut self,
        access: &impl Access,
        image: &Path,
        answer: Result<Option<PathBuf>, PortalError>,
    ) -> Result<Siblings, OpenError> {
        let chosen = answer.map_err(|error| OpenError::Portal { message: error.0 })?;
        let Some(chosen) = chosen else {
            return Ok(Siblings::Declined);
        };
        let directory = image.parent().ok_or_else(|| OpenError::Unsupported {
            path: image.to_path_buf(),
        })?;
        let wrong = || OpenError::WrongFolder {
            granted: chosen.clone(),
            path: image.to_path_buf(),
        };
        // The grant must be a non-root ancestor of the picture's folder and
        // must not broaden access to a document-portal root itself.
        let chosen_norm = normalize_lexical(&chosen)
            .filter(|path| has_normal(path))
            .ok_or_else(&wrong)?;
        let dir_norm = normalize_lexical(directory).ok_or_else(&wrong)?;
        if self.broadens_portal_root(access, &chosen_norm) {
            return Err(wrong());
        }
        let canon_chosen = access
            .canonicalize(&chosen)
            .ok()
            .and_then(|path| normalize_lexical(&path));
        let canon_dir = access
            .canonicalize(directory)
            .ok()
            .and_then(|path| normalize_lexical(&path));
        let lexical_ancestor = dir_norm.starts_with(&chosen_norm);
        let canonical_ancestor = canon_dir
            .as_deref()
            .zip(canon_chosen.as_deref())
            .is_some_and(|(dir, grant)| dir.starts_with(grant));
        if !lexical_ancestor && !canonical_ancestor {
            return Err(wrong());
        }
        access
            .list(directory)
            .map_err(|error| OpenError::from_io(directory, &error))?;
        let canon_chosen = canon_chosen
            .filter(|path| has_normal(path))
            .ok_or_else(&wrong)?;
        let canon_dir = canon_dir.ok_or_else(&wrong)?;
        if !canon_dir.starts_with(&canon_chosen)
            || (canon_chosen != chosen_norm && self.broadens_portal_root(access, &canon_chosen))
        {
            return Err(wrong());
        }
        // A non-portal grant must not authorize a path that enters through a
        // document-portal mount (e.g. a symlink inside `doc/<id>` targeting a
        // native folder).
        if !self.portal_roots.is_empty()
            && self.is_portal_path(access, directory, &canon_dir)
            && !self.is_portal_path(access, &chosen, &canon_chosen)
        {
            return Err(wrong());
        }
        if !lexical_ancestor {
            self.granted.insert(Grant {
                lexical: dir_norm,
                canonical: canon_dir,
            });
        }
        self.granted.insert(Grant {
            lexical: chosen_norm,
            canonical: canon_chosen,
        });
        Ok(Siblings::Folder(directory.to_path_buf()))
    }

    /// Finds the folder that holds the picture `image`, asking `portal` for a
    /// grant when the sandbox hides it: [`Grants::begin`], the question, and
    /// [`Grants::finish`].
    pub async fn siblings(
        &mut self,
        sandbox: Sandbox,
        portal: &mut impl DirectoryPortal,
        access: &impl Access,
        image: &Path,
    ) -> Result<Siblings, OpenError> {
        match self.begin(sandbox, access, image)? {
            Begin::Folder(directory) => Ok(Siblings::Folder(directory)),
            Begin::Ask { directory } => {
                let answer = portal.choose_directory(&directory).await;
                self.finish(access, image, answer)
            }
        }
    }

    /// Forgets every grant covering a now-unreadable `directory` (including
    /// any companion canonical entry for a symlinked runtime path) and reports
    /// whether one was revoked. When `directory` still canonicalizes, a
    /// symlink escaping to an ungranted directory does not revoke its parent's
    /// grant.
    fn revoke_covered(&mut self, access: &impl Access, directory: &Path) -> bool {
        let Some(normalized) = normalize_lexical(directory) else {
            return false;
        };
        if let Some(canon_dir) = access
            .canonicalize(directory)
            .ok()
            .and_then(|path| normalize_lexical(&path))
        {
            if !self.covers_grant(&normalized, &canon_dir) {
                return false;
            }
            self.granted
                .retain(|grant| !canon_dir.starts_with(&grant.canonical));
            return true;
        }
        let revoked_canonicals: Vec<PathBuf> = self
            .granted
            .iter()
            .filter(|grant| grant.covers_lexical(&normalized))
            .map(|grant| grant.canonical.clone())
            .collect();
        if revoked_canonicals.is_empty() {
            return false;
        }
        self.granted.retain(|grant| {
            !grant.covers_lexical(&normalized)
                && !revoked_canonicals
                    .iter()
                    .any(|revoked| revoked.starts_with(&grant.canonical))
        });
        true
    }

    /// Whether an already-listable `directory` may open without a new grant.
    fn opens_listable_folder(
        &self,
        sandbox: Sandbox,
        access: &impl Access,
        directory: &Path,
    ) -> bool {
        if sandbox == Sandbox::None {
            return true;
        }
        let Some(lexical_dir) = normalize_lexical(directory) else {
            return false;
        };
        let Ok(canonical_raw) = access.canonicalize(directory) else {
            return false;
        };
        let Some(canonical_dir) = normalize_lexical(&canonical_raw) else {
            return false;
        };
        if !self.is_portal_path(access, directory, &canonical_dir) {
            return true;
        }
        self.covers_grant(&lexical_dir, &canonical_dir)
    }

    /// Whether a single stored grant covers both the lexical and canonical
    /// views of a directory, preventing symlink escapes from broadening a
    /// grant across portal or sandbox boundaries.
    fn covers_grant(&self, lexical_dir: &Path, canonical_dir: &Path) -> bool {
        self.granted.iter().any(|grant| {
            grant.covers_lexical(lexical_dir) && canonical_dir.starts_with(&grant.canonical)
        })
    }

    /// Whether `directory` is inside a document-portal mount (or cannot be
    /// proven outside one). Fails closed when no portal root is known or a
    /// portal root cannot be inspected.
    fn is_portal_path(&self, access: &impl Access, directory: &Path, canonical_dir: &Path) -> bool {
        self.portal_roots.is_empty()
            || self.matches_portal_root(access, |root| {
                path_enters_root(directory, root) || canonical_dir.starts_with(root)
            })
    }

    /// Whether `chosen` equals or is an ancestor of any known portal root,
    /// which would broaden a single folder grant across every exported
    /// document.
    fn broadens_portal_root(&self, access: &impl Access, chosen: &Path) -> bool {
        self.matches_portal_root(access, |root| root.starts_with(chosen))
    }

    /// Evaluates `predicate` against every portal root and its resolved
    /// canonical target, failing closed (`true`) when a portal root cannot be
    /// inspected for a reason other than `NotFound`.
    fn matches_portal_root(&self, access: &impl Access, predicate: impl Fn(&Path) -> bool) -> bool {
        for root in &self.portal_roots {
            if predicate(root) {
                return true;
            }
            match resolve_portal_root(access, root) {
                Ok(Some(canon_root)) if predicate(&canon_root) => return true,
                Ok(_) => {}
                Err(()) => return true,
            }
        }
        false
    }
}

/// Resolves a portal root (`<runtime>/doc`) to its canonical target. When
/// `doc` does not exist yet (`NotFound`), resolves its parent (`<runtime>`)
/// and re-appends `doc` so a symlinked `$XDG_RUNTIME_DIR` is still matched.
fn resolve_portal_root(access: &impl Access, root: &Path) -> Result<Option<PathBuf>, ()> {
    match access.canonicalize(root) {
        Ok(canonical) => normalize_lexical(&canonical).map(Some).ok_or(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let Some((parent, name)) = root.parent().zip(root.file_name()) else {
                return Ok(None);
            };
            match access.canonicalize(parent) {
                Ok(canon_parent) => normalize_lexical(&canon_parent)
                    .map(|path| Some(path.join(name)))
                    .ok_or(()),
                Err(parent_error) if parent_error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(_) => Err(()),
            }
        }
        Err(_) => Err(()),
    }
}

/// Whether any intermediate or final normalized prefix of a rooted `path`
/// enters `root`, so traversing into a portal tree and back out through `..`
/// or a symlink still counts as touching the portal.
fn path_enters_root(path: &Path, root: &Path) -> bool {
    let mut prefix = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if matches!(prefix.components().next_back(), Some(Component::Normal(_))) {
                    prefix.pop();
                }
            }
            Component::Normal(part) => {
                prefix.push(part);
                if prefix.starts_with(root) {
                    return true;
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::CurDir => {
                prefix.push(component.as_os_str());
            }
        }
    }
    false
}

/// Normalizes a rooted path lexically by collapsing `..` without popping past
/// the root. Returns `None` for relative paths.
fn normalize_lexical(path: &Path) -> Option<PathBuf> {
    if !path.has_root() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    normalized.pop();
                }
            }
            Component::Normal(part) => normalized.push(part),
            Component::Prefix(_) | Component::RootDir | Component::CurDir => {
                normalized.push(component.as_os_str());
            }
        }
    }
    Some(normalized)
}

/// Whether a normalized path names a directory below the filesystem root.
fn has_normal(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::Normal(_)))
}

/// The document-portal mount `<runtime_dir>/doc` when `runtime_dir` is a
/// rooted non-root path containing no `..` components.
fn portal_root_from_runtime_dir(runtime_dir: &Path) -> Option<PathBuf> {
    if runtime_dir
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return None;
    }
    let normalized = normalize_lexical(runtime_dir)?;
    has_normal(&normalized).then(|| normalized.join("doc"))
}

/// Parses Linux `/proc/self/mountinfo` bytes for document-portal
/// (`fuse.portal`) mount points.
fn parse_mountinfo_portal_roots(mountinfo: &[u8]) -> BTreeSet<PathBuf> {
    let mut roots = BTreeSet::new();
    for line in mountinfo.split(|&byte| byte == b'\n') {
        let fields: Vec<&[u8]> = line.split(|&byte| byte == b' ').collect();
        let Some(&mount_point) = fields.get(4) else {
            continue;
        };
        let Some(sep_offset) = fields.iter().skip(6).position(|&field| field == b"-") else {
            continue;
        };
        let fs_index = 6 + sep_offset + 1;
        let Some(&fs_type) = fields.get(fs_index) else {
            continue;
        };
        let source = fields.get(fs_index + 1).copied().unwrap_or_default();
        if fs_type != b"fuse.portal" && !(fs_type == b"fuse" && source == b"portal") {
            continue;
        }
        if let Some(path) = unescape_mountinfo_path(mount_point)
            && let Some(normalized) = normalize_lexical(&path)
            && has_normal(&normalized)
        {
            roots.insert(normalized);
        }
    }
    roots
}

fn unescape_mountinfo_path(raw: &[u8]) -> Option<PathBuf> {
    let mut out = Vec::with_capacity(raw.len());
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'\\'
            && let Some(octal) = raw.get(index + 1..index + 4)
            && let Some(byte) = parse_octal_byte(octal)
        {
            out.push(byte);
            index += 4;
        } else {
            out.push(raw[index]);
            index += 1;
        }
    }
    bytes_to_path(out)
}

fn parse_octal_byte(digits: &[u8]) -> Option<u8> {
    if digits.len() != 3 || !digits.iter().all(|byte| (b'0'..=b'7').contains(byte)) {
        return None;
    }
    let value = u16::from(digits[0] - b'0') * 64
        + u16::from(digits[1] - b'0') * 8
        + u16::from(digits[2] - b'0');
    u8::try_from(value).ok()
}

#[cfg(unix)]
fn bytes_to_path(bytes: Vec<u8>) -> Option<PathBuf> {
    Some(PathBuf::from(OsString::from_vec(bytes)))
}

#[cfg(not(unix))]
fn bytes_to_path(bytes: Vec<u8>) -> Option<PathBuf> {
    String::from_utf8(bytes).ok().map(PathBuf::from)
}

/// Whether `error` is the sandbox saying no, as opposed to a folder that is
/// not there or is broken. A portal path that was withdrawn reports either
/// permission denied or not found.
fn is_refusal(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
    )
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        collections::{BTreeMap, BTreeSet},
        rc::Rc,
    };

    use super::*;

    /// A sandbox the test controls: which folders can be listed, what paths
    /// canonicalize to, what the user will choose, and every request the
    /// program made.
    #[derive(Clone, Default)]
    struct World(Rc<RefCell<State>>);

    #[derive(Default)]
    struct State {
        readable: BTreeSet<PathBuf>,
        canonical: BTreeMap<PathBuf, Result<PathBuf, io::ErrorKind>>,
        answers: Vec<Result<Option<PathBuf>, PortalError>>,
        requests: Vec<PathBuf>,
        /// The portal says yes but the file system does not follow.
        ignored: bool,
    }

    impl World {
        fn allow(&self, directory: impl AsRef<Path>) {
            self.0
                .borrow_mut()
                .readable
                .insert(directory.as_ref().to_path_buf());
        }

        fn map_canonical(&self, from: impl AsRef<Path>, to: Result<PathBuf, io::ErrorKind>) {
            self.0
                .borrow_mut()
                .canonical
                .insert(from.as_ref().to_path_buf(), to);
        }

        fn answer(&self, answer: Result<Option<PathBuf>, PortalError>) {
            self.0.borrow_mut().answers.push(answer);
        }

        fn revoke(&self, directory: &str) {
            self.0.borrow_mut().readable.remove(Path::new(directory));
        }

        fn requests(&self) -> Vec<PathBuf> {
            self.0.borrow().requests.clone()
        }
    }

    impl Access for World {
        fn list(&self, directory: &Path) -> io::Result<()> {
            if self.0.borrow().readable.contains(directory) {
                Ok(())
            } else {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            }
        }

        fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
            if let Some(mapped) = self.0.borrow().canonical.get(path) {
                return mapped.clone().map_err(io::Error::from);
            }
            Ok(path.to_path_buf())
        }
    }

    impl DirectoryPortal for World {
        fn choose_directory<'a>(
            &'a mut self,
            near: &'a Path,
        ) -> BoxFuture<'a, Result<Option<PathBuf>, PortalError>> {
            let mut state = self.0.borrow_mut();
            state.requests.push(near.to_path_buf());
            let answer = state.answers.remove(0);
            // A grant makes the folder readable, as a portal does.
            if answer.as_ref().is_ok_and(Option::is_some) && !state.ignored {
                state.readable.insert(near.to_path_buf());
            }
            Box::pin(async move { answer })
        }
    }

    fn open(
        grants: &mut Grants,
        sandbox: Sandbox,
        world: &World,
        image: &str,
    ) -> Result<Siblings, OpenError> {
        let mut portal = world.clone();
        pollster::block_on(grants.siblings(sandbox, &mut portal, world, Path::new(image)))
    }

    #[test]
    fn a_flatpak_asks_for_the_folder_then_reads_it_until_the_grant_is_revoked() {
        let world = World::default();
        let mut grants = Grants::default();
        let image = "/home/reader/pictures/trip/a.png";

        // The sandbox hides the folder: the user is asked once, near it.
        world.answer(Ok(Some("/home/reader/pictures/trip".into())));
        assert_eq!(
            open(&mut grants, Sandbox::Flatpak, &world, image),
            Ok(Siblings::Folder("/home/reader/pictures/trip".into()))
        );
        assert_eq!(
            world.requests(),
            [PathBuf::from("/home/reader/pictures/trip")]
        );
        assert!(grants.covers(Path::new("/home/reader/pictures/trip")));
        // `..` cannot escape a granted folder, and relative paths are never covered.
        assert!(!grants.covers(Path::new("/home/reader/pictures/trip/../../other")));
        assert!(!grants.covers(Path::new("pictures/trip")));

        // A folder that lists is read with no second question.
        assert!(matches!(
            open(&mut grants, Sandbox::Flatpak, &world, image),
            Ok(Siblings::Folder(_))
        ));
        assert_eq!(world.requests().len(), 1);

        // The user withdraws the grant: a recoverable error, and the grant is
        // forgotten.
        world.revoke("/home/reader/pictures/trip");
        let error = open(&mut grants, Sandbox::Flatpak, &world, image).unwrap_err();
        assert_eq!(
            error,
            OpenError::GrantRevoked {
                directory: "/home/reader/pictures/trip".into()
            }
        );
        assert!(error.to_string().contains("Open the picture again"));
        assert!(!grants.covers(Path::new("/home/reader/pictures/trip")));
        assert_eq!(world.requests().len(), 1);

        // Opening again asks again, and a fresh grant works.
        world.answer(Ok(Some("/home/reader/pictures".into())));
        assert!(matches!(
            open(&mut grants, Sandbox::Flatpak, &world, image),
            Ok(Siblings::Folder(_))
        ));
        assert_eq!(world.requests().len(), 2);
        assert!(grants.covers(Path::new("/home/reader/pictures/trip")));
    }

    #[test]
    fn declining_opens_the_picture_alone_and_a_portal_failure_is_reported() {
        let world = World::default();
        let mut grants = Grants::default();
        world.answer(Ok(None));
        assert_eq!(
            open(&mut grants, Sandbox::Flatpak, &world, "/p/a.png"),
            Ok(Siblings::Declined)
        );
        assert!(!grants.covers(Path::new("/p")));
        world.answer(Err(PortalError("no portal on the bus".into())));
        let error = open(&mut grants, Sandbox::Flatpak, &world, "/p/a.png").unwrap_err();
        assert!(error.to_string().contains("no portal on the bus"));
    }

    #[test]
    fn a_grant_for_another_folder_or_one_the_system_ignores_is_no_grant() {
        let world = World::default();
        let mut grants = Grants::with_runtime_dir("/run/user/1000");
        // Neither an empty answer, a relative path, the root, nor the picture
        // itself is a valid grant.
        for odd in ["", "relative", "/", "/.", "/p/a.png"] {
            world.answer(Ok(Some(odd.into())));
            let error = open(&mut grants, Sandbox::Flatpak, &world, "/p/a.png").unwrap_err();
            assert!(matches!(error, OpenError::WrongFolder { .. }), "{odd:?}");
            assert!(!grants.covers(Path::new("/elsewhere")));
            world.revoke("/p");
        }
        // Granting the portal root itself or its ancestor must not broaden
        // access across every exported document.
        for broad in ["/run/user/1000/doc", "/run/user/1000"] {
            world.answer(Ok(Some(broad.into())));
            let error = open(
                &mut grants,
                Sandbox::Flatpak,
                &world,
                "/run/user/1000/doc/1a2b/a.png",
            )
            .unwrap_err();
            assert!(matches!(error, OpenError::WrongFolder { .. }), "{broad:?}");
            assert!(!grants.covers(Path::new("/run/user/1000/doc/other")));
            world.revoke("/run/user/1000/doc/1a2b");
        }
        world.answer(Ok(Some("/elsewhere".into())));
        let error = open(&mut grants, Sandbox::Flatpak, &world, "/p/a.png").unwrap_err();
        assert!(matches!(error, OpenError::WrongFolder { .. }));
        assert!(error.to_string().contains("choose its own folder"));
        // The portal says yes but the folder still cannot be listed.
        world.revoke("/p");
        world.0.borrow_mut().ignored = true;
        world.answer(Ok(Some("/p".into())));
        let error = open(&mut grants, Sandbox::Flatpak, &world, "/p/a.png").unwrap_err();
        assert!(matches!(error, OpenError::Denied { .. }));
        assert!(!grants.covers(Path::new("/p")));
    }

    #[test]
    fn outside_a_sandbox_a_refused_folder_is_an_error_and_no_portal_is_asked() {
        let world = World::default();
        let mut grants = Grants::default();
        let error = open(&mut grants, Sandbox::None, &world, "/p/a.png").unwrap_err();
        assert_eq!(error, OpenError::Denied { path: "/p".into() });
        assert!(world.requests().is_empty());
        // Outside a sandbox a listable folder opens directly even with no
        // portal root configured.
        world.allow("/p");
        assert_eq!(
            open(&mut grants, Sandbox::None, &world, "/p/a.png"),
            Ok(Siblings::Folder("/p".into()))
        );
        let root = open(&mut grants, Sandbox::None, &world, "/");
        assert!(matches!(root, Err(OpenError::Unsupported { .. })));
    }

    #[test]
    fn a_folder_that_fails_for_another_reason_does_not_ask_for_a_grant() {
        struct Broken;
        impl Access for Broken {
            fn list(&self, _: &Path) -> io::Result<()> {
                Err(io::Error::other("input/output error"))
            }

            fn canonicalize(&self, _: &Path) -> io::Result<PathBuf> {
                Err(io::Error::other("input/output error"))
            }
        }
        let mut grants = Grants::default();
        let mut portal = World::default();
        let error = pollster::block_on(grants.siblings(
            Sandbox::Flatpak,
            &mut portal,
            &Broken,
            Path::new("/p/a.png"),
        ))
        .unwrap_err();
        assert!(error.to_string().contains("input/output error"));
        assert!(portal.requests().is_empty());
    }

    #[test]
    fn under_a_sandbox_without_a_portal_root_only_a_granted_folder_opens() {
        let world = World::default();
        let mut grants = Grants::default();
        let folder = Path::new("/home/reader/shots");
        world.allow(folder);
        world.allow("/run/user/1000/doc/1a2b");
        assert!(grants.opens_folder(Sandbox::None, &world, folder));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &world, folder));
        grants
            .finish(
                &world,
                &folder.join("a.png"),
                Ok(Some("/home/reader".into())),
            )
            .unwrap();
        assert!(grants.opens_folder(Sandbox::Flatpak, &world, folder));
        assert!(!grants.opens_folder(
            Sandbox::Flatpak,
            &world,
            Path::new("/run/user/1000/doc/1a2b")
        ));
        // Revoking the folder stops it from opening without forgetting the
        // grant before `begin` reports `GrantRevoked`.
        world.revoke("/home/reader/shots");
        assert!(!grants.opens_folder(Sandbox::Flatpak, &world, folder));
        assert!(grants.covers(folder));
    }

    #[test]
    fn flatpak_opens_listable_non_portal_folders_and_still_gates_portal_paths() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = directory.path().join("runtime");
        let portal_doc = runtime.join("doc");
        let portal_file_dir = portal_doc.join("1a2b");
        let portal_nested = portal_file_dir.join("folder/sub");
        let portal_other = portal_doc.join("other");
        let sibling_docs = runtime.join("docs/shots");
        let native_dir = directory.path().join("native/shots");
        let native_nested = native_dir.join("chapter1");
        for path in [&portal_nested, &portal_other, &sibling_docs, &native_nested] {
            std::fs::create_dir_all(path).unwrap();
        }

        let mut grants = Grants::with_runtime_dir(&runtime);

        // Non-portal listable folders, descendants, and a `docs` sibling name
        // open directly under Flatpak without a grant.
        assert!(grants.opens_folder(Sandbox::Flatpak, &FileSystem, &native_dir));
        assert!(grants.opens_folder(Sandbox::Flatpak, &FileSystem, &native_nested));
        assert!(grants.opens_folder(Sandbox::Flatpak, &FileSystem, &sibling_docs));
        assert_eq!(
            grants.begin(Sandbox::Flatpak, &FileSystem, &native_dir.join("a.png")),
            Ok(Begin::Folder(native_dir.clone()))
        );

        // Document-portal root, single-document folder, and deeper descendants
        // all require a grant even though they are listable.
        for blocked in [&portal_doc, &portal_file_dir, &portal_nested, &portal_other] {
            assert!(
                !grants.opens_folder(Sandbox::Flatpak, &FileSystem, blocked),
                "{}",
                blocked.display()
            );
            assert_eq!(
                grants.begin(Sandbox::Flatpak, &FileSystem, &blocked.join("a.png")),
                Ok(Begin::Ask {
                    directory: blocked.clone()
                })
            );
        }

        // `..` traversal into the portal is rejected, as are relative paths
        // and missing folders.
        let traversed = native_dir.join("../../runtime/doc/1a2b");
        assert!(!grants.opens_folder(Sandbox::Flatpak, &FileSystem, &traversed));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &FileSystem, Path::new("relative")));
        assert!(!grants.opens_folder(
            Sandbox::Flatpak,
            &FileSystem,
            &directory.path().join("missing")
        ));

        // Granting one document folder opens that folder and its descendants,
        // without broadening to sibling documents.
        let granted_folder = portal_file_dir.join("folder");
        grants
            .finish(
                &FileSystem,
                &portal_nested.join("a.png"),
                Ok(Some(granted_folder.clone())),
            )
            .unwrap();
        assert!(grants.opens_folder(Sandbox::Flatpak, &FileSystem, &granted_folder));
        assert!(grants.opens_folder(Sandbox::Flatpak, &FileSystem, &portal_nested));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &FileSystem, &portal_file_dir));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &FileSystem, &portal_other));

        // When `$XDG_RUNTIME_DIR/doc` does not exist yet on disk, non-portal
        // listable folders still open.
        let absent_runtime = directory.path().join("no-doc-yet");
        std::fs::create_dir(&absent_runtime).unwrap();
        let grants_absent_doc = Grants::with_runtime_dir(&absent_runtime);
        assert!(grants_absent_doc.opens_folder(Sandbox::Flatpak, &FileSystem, &native_dir));
    }

    #[cfg(unix)]
    #[test]
    fn flatpak_symlinks_and_permissions_cannot_cross_the_portal_boundary() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let directory = tempfile::tempdir().unwrap();
        let runtime_real = directory.path().join("runtime-real");
        let runtime_link = directory.path().join("runtime-link");
        let portal_a = runtime_real.join("doc/doc-a");
        let portal_b = runtime_real.join("doc/doc-b");
        let native_a = directory.path().join("native-a");
        let native_b = directory.path().join("native-b");
        let locked = directory.path().join("locked");
        for path in [&portal_a, &portal_b, &native_a, &native_b, &locked] {
            std::fs::create_dir_all(path).unwrap();
        }
        symlink(&runtime_real, &runtime_link).unwrap();

        // Symlink outside portal -> portal dir, and inside portal -> native dir
        // or another portal doc.
        let link_to_portal = native_a.join("to-portal");
        symlink(&portal_a, &link_to_portal).unwrap();
        let link_portal_to_native = portal_a.join("to-native");
        symlink(&native_b, &link_portal_to_native).unwrap();
        let link_portal_to_other_doc = portal_a.join("to-doc-b");
        symlink(&portal_b, &link_portal_to_other_doc).unwrap();
        let link_native_to_native = native_a.join("to-native-b");
        symlink(&native_b, &link_native_to_native).unwrap();

        let mut grants = Grants::with_runtime_dir(&runtime_link);

        // Both the symlinked and canonical runtime paths are recognized as
        // portal paths, as are symlinks pointing into or out of the portal.
        assert!(!grants.opens_folder(Sandbox::Flatpak, &FileSystem, &portal_a));
        assert!(!grants.opens_folder(
            Sandbox::Flatpak,
            &FileSystem,
            &runtime_link.join("doc/doc-a")
        ));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &FileSystem, &link_to_portal));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &FileSystem, &link_portal_to_native));
        // Traversing into the portal and back out via `..` stays blocked even
        // when the target is an existing, listable native folder, and even
        // with a leading `..` before the portal root.
        let through_portal = runtime_link.join("doc/doc-a/../../../native-b");
        assert!(FileSystem.list(&through_portal).is_ok());
        assert!(!grants.opens_folder(Sandbox::Flatpak, &FileSystem, &through_portal));
        let leading_parent_through_portal =
            native_a.join("../runtime-link/doc/doc-a/../../../native-b");
        assert!(FileSystem.list(&leading_parent_through_portal).is_ok());
        assert!(!grants.opens_folder(
            Sandbox::Flatpak,
            &FileSystem,
            &leading_parent_through_portal
        ));
        // A symlink between two native listable folders opens.
        assert!(grants.opens_folder(Sandbox::Flatpak, &FileSystem, &link_native_to_native));

        // Granting `native_b` does not let a portal symlink targeting `native_b`
        // open through the portal path, nor can `finish` attach a native grant
        // to a portal symlink.
        assert!(matches!(
            grants.finish(
                &FileSystem,
                &link_portal_to_native.join("a.png"),
                Ok(Some(native_b.clone()))
            ),
            Err(OpenError::WrongFolder { .. })
        ));
        grants
            .finish(
                &FileSystem,
                &native_b.join("a.png"),
                Ok(Some(native_b.clone())),
            )
            .unwrap();
        assert!(!grants.opens_folder(Sandbox::Flatpak, &FileSystem, &link_portal_to_native));

        // Granting `portal_a` via its canonical path works when opened through
        // `runtime_link`, and does not broaden across symlinks inside `portal_a`
        // to `portal_b` or `native_b`.
        let portal_a_via_link = runtime_link.join("doc/doc-a");
        grants
            .finish(
                &FileSystem,
                &portal_a_via_link.join("a.png"),
                Ok(Some(portal_a.clone())),
            )
            .unwrap();
        assert!(grants.opens_folder(Sandbox::Flatpak, &FileSystem, &portal_a_via_link));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &FileSystem, &link_portal_to_other_doc));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &FileSystem, &link_portal_to_native));

        // A symlink inside a granted folder pointing to an unlistable folder
        // outside that grant must ask for a grant rather than falsely revoking
        // the parent folder's grant.
        let link_portal_to_locked = portal_a.join("to-locked");
        symlink(&locked, &link_portal_to_locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o300)).unwrap();
        let locked_listable = grants.opens_folder(Sandbox::Flatpak, &FileSystem, &locked);
        let escape_begin = grants.begin(
            Sandbox::Flatpak,
            &FileSystem,
            &link_portal_to_locked.join("a.png"),
        );
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!locked_listable);
        assert_eq!(
            escape_begin,
            Ok(Begin::Ask {
                directory: link_portal_to_locked.clone()
            })
        );
        assert!(grants.opens_folder(Sandbox::Flatpak, &FileSystem, &portal_a_via_link));

        // Revoking a grant through its symlinked runtime path clears both the
        // lexical alias and its companion canonical grant (both when chmodded
        // and when vanished).
        std::fs::set_permissions(&portal_a, std::fs::Permissions::from_mode(0o300)).unwrap();
        let revoked = grants.begin(
            Sandbox::Flatpak,
            &FileSystem,
            &portal_a_via_link.join("a.png"),
        );
        std::fs::set_permissions(&portal_a, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            revoked,
            Err(OpenError::GrantRevoked {
                directory: portal_a_via_link.clone()
            })
        );
        assert!(!grants.covers(&portal_a_via_link));
        assert!(!grants.covers(&portal_a));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &FileSystem, &portal_a));

        // Grant again through `runtime_link`, then remove the directory so
        // `canonicalize` fails on revocation: both entries must still be dropped.
        let transient = runtime_real.join("doc/transient");
        let transient_via_link = runtime_link.join("doc/transient");
        std::fs::create_dir(&transient).unwrap();
        grants
            .finish(
                &FileSystem,
                &transient_via_link.join("a.png"),
                Ok(Some(transient.clone())),
            )
            .unwrap();
        std::fs::remove_dir(&transient).unwrap();
        assert_eq!(
            grants.begin(
                Sandbox::Flatpak,
                &FileSystem,
                &transient_via_link.join("a.png")
            ),
            Err(OpenError::GrantRevoked {
                directory: transient_via_link.clone()
            })
        );
        assert!(!grants.covers(&transient_via_link));
        assert!(!grants.covers(&transient));

        // A symlink pointing at the portal root cannot be accepted as a grant.
        let link_to_doc_root = native_a.join("to-doc-root");
        symlink(runtime_real.join("doc"), &link_to_doc_root).unwrap();
        assert!(matches!(
            grants.finish(
                &FileSystem,
                &link_to_doc_root.join("doc-b/a.png"),
                Ok(Some(link_to_doc_root.clone()))
            ),
            Err(OpenError::WrongFolder { .. })
        ));

        // When `$XDG_RUNTIME_DIR` traverses a symlink and `<runtime>/doc` does
        // not exist yet on disk, granting the canonical runtime dir itself is
        // still rejected so it cannot later cover `<runtime>/doc/*`.
        let future_runtime_real = directory.path().join("future-runtime-real");
        let future_runtime_link = directory.path().join("future-runtime-link");
        std::fs::create_dir_all(future_runtime_real.join("sub")).unwrap();
        symlink(&future_runtime_real, &future_runtime_link).unwrap();
        let mut future_grants = Grants::with_runtime_dir(&future_runtime_link);
        assert!(matches!(
            future_grants.finish(
                &FileSystem,
                &future_runtime_real.join("sub/a.png"),
                Ok(Some(future_runtime_real.clone()))
            ),
            Err(OpenError::WrongFolder { .. })
        ));

        // Post-grant symlink hijacking: replacing a granted folder with a
        // symlink to a portal doc does not transfer the grant.
        let movable = directory.path().join("movable");
        std::fs::create_dir(&movable).unwrap();
        let mut isolated = Grants::default();
        isolated
            .finish(
                &FileSystem,
                &movable.join("a.png"),
                Ok(Some(movable.clone())),
            )
            .unwrap();
        assert!(isolated.opens_folder(Sandbox::Flatpak, &FileSystem, &movable));
        std::fs::remove_dir(&movable).unwrap();
        symlink(&portal_b, &movable).unwrap();
        assert!(!isolated.opens_folder(Sandbox::Flatpak, &FileSystem, &movable));
    }

    #[test]
    fn invalid_runtime_dirs_and_unreadable_portal_roots_fail_closed() {
        let world = World::default();
        world.allow("/home/reader/shots");
        world.allow("relative");
        for bad in ["", "relative", "/run/../tmp", "/", "/.", "///"] {
            let grants = Grants::with_runtime_dir(bad);
            assert!(
                !grants.opens_folder(Sandbox::Flatpak, &world, Path::new("/home/reader/shots")),
                "{bad:?}"
            );
        }

        // A listable relative directory fails closed under Flatpak.
        let mut grants = Grants::with_runtime_dir("/run/user/1000");
        assert!(!grants.opens_folder(Sandbox::Flatpak, &world, Path::new("relative")));
        assert_eq!(
            grants.begin(Sandbox::Flatpak, &world, Path::new("relative/a.png")),
            Ok(Begin::Ask {
                directory: PathBuf::from("relative")
            })
        );

        // A non-NotFound canonicalize error or non-rooted canonical result on
        // the portal root (or its parent when `doc` is absent) fails closed.
        world.map_canonical("/run/user/1000/doc", Err(io::ErrorKind::PermissionDenied));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &world, Path::new("/home/reader/shots")));
        world.map_canonical("/run/user/1000/doc", Ok(PathBuf::from("relative")));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &world, Path::new("/home/reader/shots")));
        world.map_canonical("/run/user/1000/doc", Err(io::ErrorKind::NotFound));
        world.map_canonical("/run/user/1000", Err(io::ErrorKind::PermissionDenied));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &world, Path::new("/home/reader/shots")));
        world.map_canonical("/run/user/1000", Err(io::ErrorKind::NotFound));
        assert!(grants.opens_folder(Sandbox::Flatpak, &world, Path::new("/home/reader/shots")));

        // A canonicalize error or non-rooted canonical result on the directory
        // fails closed in both `opens_folder` and `finish`.
        world.map_canonical("/home/reader/shots", Err(io::ErrorKind::PermissionDenied));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &world, Path::new("/home/reader/shots")));
        assert!(matches!(
            grants.finish(
                &world,
                Path::new("/home/reader/shots/a.png"),
                Ok(Some("/home/reader".into()))
            ),
            Err(OpenError::WrongFolder { .. })
        ));
        world.map_canonical("/home/reader/shots", Ok(PathBuf::from("relative")));
        assert!(!grants.opens_folder(Sandbox::Flatpak, &world, Path::new("/home/reader/shots")));
    }

    #[test]
    fn mountinfo_parsing_extracts_portal_mounts_and_ignores_other_filesystems() {
        let mut raw = Vec::new();
        raw.extend_from_slice(
            b"36 35 0:67 /by-app/app /run/user/1000/doc rw,nosuid shared:1 - fuse.portal portal rw\n",
        );
        // Escaped space `\040` and literal `\134040` (backslash followed by `040`)
        // in a single pass, plus `fuse` + `portal` form.
        raw.extend_from_slice(
            b"37 35 0:68 / /run/user/1000/my\\040doc\\134040 rw - fuse portal rw\n",
        );
        // Invalid octal escape `\400` and short escape `\9` stay literal.
        raw.extend_from_slice(
            b"38 35 0:69 / /run/user/1000/raw\\400\\9doc rw - fuse.portal portal rw\n",
        );
        // Non-UTF-8 bytes on an unrelated mount line must not break parsing.
        raw.extend_from_slice(b"39 35 0:70 / /mnt/bad\xffpath rw - ext4 /dev/sda1 rw\n");
        // Other FUSE filesystems, root `/`, and malformed lines are ignored.
        raw.extend_from_slice(b"40 35 0:71 / /mnt/ssh rw - fuse.sshfs user@host:/ rw\n");
        raw.extend_from_slice(b"41 35 0:72 / / rw - fuse.portal portal rw\n");
        raw.extend_from_slice(b"malformed line\n");
        raw.extend_from_slice(b"42 35 0:73 / /no/separator rw\n");
        raw.extend_from_slice(b"43 35 0:74 / /trailing/sep rw -\n");

        let grants = Grants::from_parts(None, Some(&raw));
        let world = World::default();
        world.allow("/run/user/1000/doc/1a2b");
        world.allow("/run/user/1000/my doc\\040/1a2b");
        world.allow("/run/user/1000/raw\\400\\9doc/1a2b");
        world.allow("/mnt/ssh/shots");

        assert!(!grants.opens_folder(
            Sandbox::Flatpak,
            &world,
            Path::new("/run/user/1000/doc/1a2b")
        ));
        assert!(!grants.opens_folder(
            Sandbox::Flatpak,
            &world,
            Path::new("/run/user/1000/my doc\\040/1a2b")
        ));
        assert!(!grants.opens_folder(
            Sandbox::Flatpak,
            &world,
            Path::new("/run/user/1000/raw\\400\\9doc/1a2b")
        ));
        assert!(grants.opens_folder(Sandbox::Flatpak, &world, Path::new("/mnt/ssh/shots")));

        // Smoke `for_sandbox` / `from_env` without mutating process env vars.
        let _ = Grants::for_sandbox(Sandbox::None);
        let _ = Grants::for_sandbox(Sandbox::Flatpak);
    }

    #[test]
    fn the_sandbox_is_read_from_what_flatpak_leaves_behind() {
        assert_eq!(Sandbox::detect(true, None), Sandbox::Flatpak);
        assert_eq!(Sandbox::detect(false, Some("flatpak")), Sandbox::Flatpak);
        assert_eq!(Sandbox::detect(false, Some("podman")), Sandbox::None);
        assert_eq!(Sandbox::detect(false, None), Sandbox::None);
        // This process is not one of Leafturn's Flatpak builds under test.
        let _ = Sandbox::current();
    }

    #[test]
    fn the_real_file_system_lists_a_folder_and_refuses_a_missing_one() {
        let directory = tempfile::tempdir().unwrap();
        assert!(FileSystem.list(directory.path()).is_ok());
        assert!(FileSystem.canonicalize(directory.path()).is_ok());
        assert_eq!(
            FileSystem
                .list(&directory.path().join("gone"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }
}
