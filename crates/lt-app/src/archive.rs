//! Discovers the optional RAR pack and starts it on its first archive open.

use std::path::Path;

use lt_format_api::FormatProvider;
use lt_format_host::registry::Registry;

pub(super) fn is_rar(path: &Path) -> bool {
    super::extension_is(path, "rar") || super::extension_is(path, "cbr")
}

pub(super) fn register_rar(archives: &mut Registry, path: &Path) -> Result<(), String> {
    register_rar_with(archives, path, pack::discover)
}

fn register_rar_with(
    archives: &mut Registry,
    path: &Path,
    discover: impl FnOnce(bool) -> Result<Box<dyn FormatProvider>, String>,
) -> Result<(), String> {
    let required = is_rar(path) && !path.is_dir();
    match discover(required) {
        Ok(provider) => super::register(
            archives,
            provider,
            lt_format_host::registry::Executor::Worker,
        ),
        Err(error) if required => return Err(error),
        Err(_) => {}
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
mod pack {
    pub(super) fn discover(_: bool) -> Result<Box<dyn lt_format_api::FormatProvider>, String> {
        Err("The RAR/CBR archive worker currently supports Linux".into())
    }
}

#[cfg(target_os = "linux")]
mod pack {
    use std::{ffi::OsString, path::PathBuf};

    use lt_format_api::{
        AccessClass, ByteSource, FormatProvider, MediaClass, ProbeResult, ProviderError,
        ProviderInfo, Session,
    };
    use lt_format_host::{
        book::MEMBER_BYTES,
        worker::{WorkerProvider, WorkerSpec},
    };

    pub(super) fn discover(required: bool) -> Result<Box<dyn FormatProvider>, String> {
        let program = program(
            std::env::var_os("LEAFTURN_RAR_WORKER"),
            std::env::current_exe(),
        )?;
        Ok(Box::new(RarPack::new(program, required)))
    }

    fn program(
        configured: Option<OsString>,
        current_exe: std::io::Result<PathBuf>,
    ) -> Result<PathBuf, String> {
        let program = match configured {
            Some(path) => PathBuf::from(path),
            None => current_exe
                .map_err(|error| error.to_string())?
                .with_file_name("lt-archive-worker"),
        };
        if !program.is_file() {
            return Err(format!(
                "RAR/CBR needs the archive pack at {}. Set LEAFTURN_RAR_WORKER to its path.",
                program.display()
            ));
        }
        program.canonicalize().map_err(|error| error.to_string())
    }

    struct RarPack {
        info: ProviderInfo,
        program: PathBuf,
        required: bool,
        worker: Option<Result<WorkerProvider, ProviderError>>,
    }

    impl RarPack {
        fn new(program: PathBuf, required: bool) -> Self {
            Self {
                info: ProviderInfo {
                    id: "org.leafturn.rar".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    media: vec![MediaClass::Archive],
                    extensions: vec!["rar".into(), "cbr".into()],
                },
                program,
                required,
                worker: None,
            }
        }
    }

    impl FormatProvider for RarPack {
        fn info(&self) -> &ProviderInfo {
            &self.info
        }

        fn probe(&mut self, head: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
            Ok(
                if head.starts_with(b"Rar!\x1a\x07\x00")
                    || head.starts_with(b"Rar!\x1a\x07\x01\x00")
                {
                    ProbeResult {
                        score: 100,
                        media: MediaClass::Archive,
                        access: AccessClass::Forward,
                    }
                } else {
                    ProbeResult::NOT_MINE
                },
            )
        }

        fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
            let worker = self.worker.get_or_insert_with(|| {
                let started = start(&self.program, &self.info.id);
                if !self.required
                    && let Err(error) = &started
                {
                    eprintln!("{error}");
                }
                started
            });
            match worker {
                Ok(worker) => worker.open(source),
                Err(error) if self.required => Err(error.clone()),
                Err(_) => Err(ProviderError::Unsupported),
            }
        }
    }

    fn start(
        program: &std::path::Path,
        expected_id: &str,
    ) -> Result<WorkerProvider, ProviderError> {
        let mut spec = WorkerSpec::new(program.to_owned());
        spec.arena_bytes = u64::from(MEMBER_BYTES);
        let worker = WorkerProvider::start(spec).map_err(|error| {
            ProviderError::DependencyMissing(format!(
                "could not start archive pack at {} — {error}",
                program.display()
            ))
        })?;
        if worker.info().id != expected_id {
            return Err(ProviderError::DependencyMissing(format!(
                "archive pack at {} reported provider {}",
                program.display(),
                worker.info().id
            )));
        }
        Ok(worker)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn archive_pack_discovery_uses_the_override_or_reader_sibling() {
            let directory = tempfile::tempdir().unwrap();
            let executable = directory.path().join("leafturn");
            let worker = directory.path().join("lt-archive-worker");
            assert!(
                program(None, Ok(executable.clone()))
                    .unwrap_err()
                    .contains("lt-archive-worker")
            );
            std::fs::write(&worker, []).unwrap();
            assert_eq!(
                program(None, Ok(executable)),
                Ok(worker.canonicalize().unwrap())
            );
            assert_eq!(
                program(Some(worker.clone().into_os_string()), Ok(PathBuf::new())),
                Ok(worker.canonicalize().unwrap())
            );
            assert!(program(None, Err(std::io::Error::other("no executable path"))).is_err());
        }

        #[test]
        fn a_broken_optional_pack_does_not_hide_zip_pages() {
            use lt_format_host::book::{Book, ZipOptions};
            use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};

            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("book.cbz");
            let mut zip = ZipBuilder::new(std::fs::File::create(&path).unwrap());
            zip.add(
                MemberSpec::stored(b"page.png"),
                include_bytes!("../../../providers/lt-png/tests/fixtures/rgba-41-adam7.png"),
            )
            .unwrap();
            zip.add(
                MemberSpec::stored(b"chapter.cbr"),
                include_bytes!("../../../fixtures/kill-test/sample.cbr"),
            )
            .unwrap();
            zip.finish(b"", Zip64::Auto).unwrap();
            let mut archives = crate::Registry::default();
            archives.register_zip(&ZipOptions::default()).unwrap();
            let broken_pack = |required| -> Result<Box<dyn FormatProvider>, String> {
                Ok(Box::new(RarPack::new(PathBuf::from("/bin/true"), required)))
            };
            crate::archive::register_rar_with(&mut archives, &path, broken_pack).unwrap();
            assert!(archives.supports_extension(MediaClass::Archive, "cbr"));
            let book = Book::open(
                &path,
                &mut archives,
                crate::stills(crate::StillPolicy::default()),
            )
            .unwrap();
            assert_eq!(book.count(), 1);
            assert_eq!(book.name(0).as_deref(), Some("page.png"));

            let rar_path = directory.path().join("chapter.cbr");
            std::fs::write(
                &rar_path,
                include_bytes!("../../../fixtures/kill-test/sample.cbr"),
            )
            .unwrap();
            let mut archives = crate::Registry::default();
            crate::archive::register_rar_with(&mut archives, &rar_path, broken_pack).unwrap();
            let result = Book::open(
                &rar_path,
                &mut archives,
                crate::stills(crate::StillPolicy::default()),
            );
            assert!(
                matches!(result, Err(error) if error.to_string().contains("could not start archive pack"))
            );
        }

        #[test]
        fn probing_rar_and_cbr_does_not_start_the_pack() {
            let mut provider = RarPack::new(PathBuf::from("missing-pack"), true);
            assert_eq!(provider.info().extensions, ["rar", "cbr"]);
            assert_eq!(
                provider.probe(b"PK\x03\x04", Some("book.zip")).unwrap(),
                ProbeResult::NOT_MINE
            );
            assert_eq!(
                provider
                    .probe(b"Rar!\x1a\x07\x00", Some("book.cbr"))
                    .unwrap()
                    .score,
                100
            );
            assert_eq!(
                provider
                    .probe(b"Rar!\x1a\x07\x01\x00", Some("book.rar"))
                    .unwrap()
                    .score,
                100
            );
            assert!(provider.worker.is_none());
            assert!(matches!(
                provider.open(Box::new(lt_format_host::source::MemorySource(std::sync::Arc::from(&b"rar"[..])))),
                Err(ProviderError::DependencyMissing(message)) if message.contains("missing-pack")
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_direct_rar_or_cbr_requires_the_optional_pack() {
        let directory = tempfile::tempdir().unwrap();
        let folder = directory.path().join("folder.rar");
        std::fs::create_dir(&folder).unwrap();
        let mut registry = Registry::default();
        let missing = |_| Err("archive pack unavailable".into());
        assert_eq!(register_rar_with(&mut registry, &folder, missing), Ok(()));
        assert_eq!(
            register_rar_with(&mut registry, &directory.path().join("book.cbz"), missing),
            Ok(())
        );
        for name in ["book.RAR", "book.cbr"] {
            assert_eq!(
                register_rar_with(&mut registry, &directory.path().join(name), missing),
                Err("archive pack unavailable".into())
            );
        }
    }
}
