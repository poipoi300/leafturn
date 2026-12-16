//! Reading the other pictures beside one the user chose, under a sandbox.
//!
//! A Flatpak portal hands the program only the file it was given, so a
//! picture's siblings cannot be listed until the user grants its folder
//! (PLAN §10). The program asks through [`DirectoryPortal`], remembers what
//! was granted for the run, and judges every later open by whether the folder
//! can still be listed, so a grant the user later withdraws becomes a
//! recoverable [`OpenError::GrantRevoked`] and the next open asks again.
//!
//! The portal and the file system are traits, so the whole flow runs in tests
//! with no portal and no sandbox.

use std::{
    collections::BTreeSet,
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
};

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

/// The file system, as far as listing a folder is concerned.
pub trait Access {
    /// Whether `directory` can be listed.
    fn list(&self, directory: &Path) -> io::Result<()>;
}

/// The real file system.
#[derive(Clone, Copy, Debug, Default)]
pub struct FileSystem;

impl Access for FileSystem {
    fn list(&self, directory: &Path) -> io::Result<()> {
        std::fs::read_dir(directory).map(drop)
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

/// The folders the user granted during this run.
#[derive(Debug, Default)]
pub struct Grants {
    granted: BTreeSet<PathBuf>,
}

impl Grants {
    /// Whether a grant covers `directory`.
    pub fn covers(&self, directory: &Path) -> bool {
        self.granted
            .iter()
            .any(|granted| directory.starts_with(granted))
    }

    /// Whether `directory`, the folder of a picture opened on its own, opens
    /// as the book with it without asking. With no sandbox the file system
    /// decides. Under a sandbox only a folder the user granted during this run
    /// opens: a portal hands over a picture alone, in a folder of the
    /// portal's own that is not the user's.
    pub fn opens_folder(&self, sandbox: Sandbox, directory: &Path) -> bool {
        sandbox == Sandbox::None || self.covers(directory)
    }

    /// The first half of finding the folder that holds the picture `image`.
    ///
    /// A folder that lists is simply read. One that does not, and was granted
    /// before, has had its grant revoked: the grant is forgotten and the
    /// error says to open the picture again. One that does not and was never
    /// granted must be asked for under a sandbox, and is reported as refused
    /// anywhere else. The caller asks the user and passes the answer to
    /// [`Grants::finish`], so no state is held while the user decides.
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
            return Ok(Begin::Folder(directory.to_path_buf()));
        };
        if self.covers(directory) {
            self.granted
                .retain(|granted| !directory.starts_with(granted));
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
    /// asked. A folder that does not hold the picture, or that still cannot be
    /// listed although the portal agreed, is no grant.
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
        // The grant must be an ancestor of the picture's folder, which is what
        // `covers` later asks. An empty path is a prefix of every path.
        if chosen.as_os_str().is_empty() || !directory.starts_with(&chosen) {
            return Err(OpenError::WrongFolder {
                granted: chosen,
                path: image.to_path_buf(),
            });
        }
        access
            .list(directory)
            .map_err(|error| OpenError::from_io(directory, &error))?;
        self.granted.insert(chosen);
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
    use std::{cell::RefCell, collections::BTreeSet, rc::Rc};

    use super::*;

    /// A sandbox the test controls: which folders can be listed, what the
    /// user will choose, and every request the program made.
    #[derive(Clone, Default)]
    struct World(Rc<RefCell<State>>);

    #[derive(Default)]
    struct State {
        readable: BTreeSet<PathBuf>,
        answers: Vec<Result<Option<PathBuf>, PortalError>>,
        requests: Vec<PathBuf>,
        /// The portal says yes but the file system does not follow.
        ignored: bool,
    }

    impl World {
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
        let mut grants = Grants::default();
        // Neither an empty answer nor the picture itself is a folder around it.
        for odd in ["", "/p/a.png"] {
            world.answer(Ok(Some(odd.into())));
            let error = open(&mut grants, Sandbox::Flatpak, &world, "/p/a.png").unwrap_err();
            assert!(matches!(error, OpenError::WrongFolder { .. }), "{odd:?}");
            assert!(!grants.covers(Path::new("/elsewhere")));
            world.revoke("/p");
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
    fn under_a_sandbox_only_a_granted_folder_opens_with_its_picture() {
        let mut grants = Grants::default();
        let folder = Path::new("/home/reader/shots");
        assert!(grants.opens_folder(Sandbox::None, folder));
        assert!(!grants.opens_folder(Sandbox::Flatpak, folder));
        grants.granted.insert(PathBuf::from("/home/reader"));
        assert!(grants.opens_folder(Sandbox::Flatpak, folder));
        assert!(!grants.opens_folder(Sandbox::Flatpak, Path::new("/run/user/1000/doc/1a2b")));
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
        assert_eq!(
            FileSystem
                .list(&directory.path().join("gone"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }
}
