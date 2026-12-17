//! 3D scene pages: `.glb` and `.gltf` files show a still preview drawn by the
//! confined `lt-scene-worker`.
//!
//! The worker starts the first time the reader builds a still registry, and
//! every registry shares it, as the media pack's page worker does for videos.
//! Without the worker, scenes are not pages. Interactive orbit, pan and zoom
//! are not wired to the reader yet.

use lt_format_host::registry::Registry;

/// Adds the scene page worker to `stills`, when it is installed and starts.
#[cfg(target_os = "linux")]
pub(super) fn register(stills: &mut Registry) {
    register_with(stills, pages());
}

/// Adds `pages`, when there is one, to `stills` as an out-of-process provider.
#[cfg(target_os = "linux")]
fn register_with(
    stills: &mut Registry,
    pages: Option<impl lt_format_api::FormatProvider + 'static>,
) {
    if let Some(pages) = pages {
        super::register(
            stills,
            Box::new(pages),
            lt_format_host::registry::Executor::Worker,
        );
    }
}

/// Scenes are pages only where the scene worker runs.
#[cfg(not(target_os = "linux"))]
pub(super) const fn register(_: &mut Registry) {}

#[cfg(target_os = "linux")]
use linux::pages;

#[cfg(target_os = "linux")]
mod linux {
    use std::{ffi::OsString, path::PathBuf, sync::OnceLock};

    use lt_format_host::scene::ScenePages;

    /// The shared page worker, started the first time it is asked for.
    /// `None`, for the rest of the session, when it is not installed or does
    /// not start.
    pub(super) fn pages() -> Option<ScenePages> {
        static PAGES: OnceLock<Option<ScenePages>> = OnceLock::new();
        PAGES
            .get_or_init(|| {
                program(
                    std::env::var_os("LEAFTURN_SCENE_WORKER"),
                    std::env::current_exe(),
                )
                .and_then(start)
            })
            .clone()
    }

    /// Starts the confined page worker at `program`.
    pub(super) fn start(program: PathBuf) -> Option<ScenePages> {
        ScenePages::start(program.clone())
            .inspect_err(|error| {
                eprintln!(
                    "3D scenes are not pages: the scene worker at {} did not start — {error}",
                    program.display()
                );
            })
            .ok()
    }

    /// The page worker's executable: `LEAFTURN_SCENE_WORKER`, or
    /// `lt-scene-worker` beside this one, when the file exists.
    pub(super) fn program(
        configured: Option<OsString>,
        current_exe: std::io::Result<PathBuf>,
    ) -> Option<PathBuf> {
        let program = match configured {
            Some(path) => PathBuf::from(path),
            None => current_exe.ok()?.with_file_name("lt-scene-worker"),
        };
        std::fs::canonicalize(program)
            .ok()
            .filter(|program| program.is_file())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::path::{Path, PathBuf};

    use lt_format_api::{
        ByteSource, FormatProvider, MediaClass, ProbeResult, ProviderError, ProviderInfo, Session,
    };
    use lt_format_host::registry::Registry;
    use lt_format_host::scene::{SCENE_PROVIDER_ID, ScenePages};

    use super::linux::{pages, program, start};
    use crate::{StillPolicy, stills};

    #[test]
    fn the_scene_worker_is_the_override_or_the_readers_sibling() {
        let dir = tempfile::tempdir().unwrap();
        let reader = dir.path().join("lt-app");
        assert_eq!(program(None, Ok(reader.clone())), None);
        let worker = dir.path().join("lt-scene-worker");
        std::fs::write(&worker, []).unwrap();
        assert_eq!(
            program(None, Ok(reader)),
            Some(worker.canonicalize().unwrap())
        );
        assert_eq!(
            program(Some(worker.clone().into_os_string()), Ok(PathBuf::new())),
            Some(worker.canonicalize().unwrap())
        );
        assert_eq!(
            program(None, Err(std::io::Error::other("no executable path"))),
            None
        );
        assert_eq!(
            program(Some(dir.path().as_os_str().to_owned()), Ok(PathBuf::new())),
            None,
            "a directory is not a worker"
        );
        assert_eq!(
            program(
                Some(Path::new("/nonexistent/lt-scene-worker").into()),
                Ok(PathBuf::new())
            ),
            None
        );
        // A program that is not a worker never says hello.
        assert!(start(PathBuf::from("/bin/true")).is_none());
        // Without a worker beside the test binary, scenes are not pages.
        let found = pages();
        if std::env::var_os("LEAFTURN_SCENE_WORKER").is_none() {
            assert!(found.is_none());
            let stills = stills(StillPolicy::default());
            assert!(!stills.supports_extension(MediaClass::Model3d, "glb"));
            assert!(!stills.supports_extension(MediaClass::Model3d, "gltf"));
        }
    }

    /// Reports itself as the scene worker and recognises nothing.
    struct Scenes(ProviderInfo);

    impl FormatProvider for Scenes {
        fn info(&self) -> &ProviderInfo {
            &self.0
        }

        fn probe(&mut self, _: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
            Ok(ProbeResult::NOT_MINE)
        }

        fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
            Err(ProviderError::Unsupported)
        }
    }

    #[test]
    fn a_running_scene_worker_makes_scene_files_pages() {
        let pages = ScenePages::new(Scenes(ProviderInfo {
            id: SCENE_PROVIDER_ID.into(),
            version: "1".into(),
            media: vec![MediaClass::Model3d],
            extensions: vec!["glb".into(), "gltf".into()],
        }))
        .unwrap();
        let mut stills = Registry::default();
        super::register_with(&mut stills, None::<ScenePages>);
        assert!(!stills.supports_extension(MediaClass::Model3d, "glb"));
        super::register_with(&mut stills, Some(pages));
        assert!(stills.supports_extension(MediaClass::Model3d, "glb"));
        assert!(stills.supports_extension(MediaClass::Model3d, "GLTF"));
        assert!(lt_format_host::book::is_page(
            &stills,
            Path::new("models/scene.glb")
        ));
        assert!(!lt_format_host::book::is_page(
            &stills,
            Path::new("models/scene.bin")
        ));
    }
}
