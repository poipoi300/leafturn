//! Discovers optional archive workers and starts each on its first archive open.

use std::path::Path;

use lt_format_api::FormatProvider;
use lt_format_host::book::ZipOptions;
use lt_format_host::registry::Registry;

#[derive(Clone, Copy)]
enum ArchiveKind {
    Rar,
    SevenZip,
    Tar,
    Lha,
}

impl ArchiveKind {
    const ALL: [Self; 4] = [Self::Rar, Self::SevenZip, Self::Tar, Self::Lha];

    const fn extensions(self) -> [&'static str; 2] {
        match self {
            Self::Rar => ["rar", "cbr"],
            Self::SevenZip => ["7z", "cb7"],
            Self::Tar => ["tar", "cbt"],
            Self::Lha => ["lha", "lzh"],
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Rar => "RAR/CBR",
            Self::SevenZip => "7z/CB7",
            Self::Tar => "TAR/CBT",
            Self::Lha => "LHA/LZH",
        }
    }

    fn matches(self, path: &Path) -> bool {
        self.extensions()
            .into_iter()
            .any(|extension| super::extension_is(path, extension))
    }
}

pub(super) fn is_worker_archive(path: &Path) -> bool {
    ArchiveKind::ALL.into_iter().any(|kind| kind.matches(path))
}

pub(super) fn register_workers(
    archives: &mut Registry,
    path: &Path,
    zip: &ZipOptions,
) -> Result<(), String> {
    register_workers_with(archives, path, zip, pack::discover)
}

fn register_workers_with(
    archives: &mut Registry,
    path: &Path,
    zip: &ZipOptions,
    mut discover: impl FnMut(ArchiveKind, bool) -> Result<Box<dyn FormatProvider>, String>,
) -> Result<(), String> {
    let needs_worker = !path.is_dir() && !zip.matches(path);
    for kind in ArchiveKind::ALL {
        let required = needs_worker && kind.matches(path);
        match discover(kind, required) {
            Ok(provider) => super::register(
                archives,
                provider,
                lt_format_host::registry::Executor::Worker,
            ),
            Err(error) if required => return Err(error),
            Err(_) => {}
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
mod pack {
    use super::ArchiveKind;

    pub(super) fn discover(
        kind: ArchiveKind,
        _: bool,
    ) -> Result<Box<dyn lt_format_api::FormatProvider>, String> {
        Err(format!(
            "The {} archive worker currently supports Linux",
            kind.name()
        ))
    }
}

#[cfg(target_os = "linux")]
mod pack {
    use std::{ffi::OsString, path::PathBuf};

    use lt_format_api::{
        AccessClass, ByteSource, FormatProvider, MediaClass, ProbeResult, ProviderError,
        ProviderInfo, Session, archive_head,
    };
    use lt_format_host::{
        book::MEMBER_BYTES,
        worker::{WorkerProvider, WorkerSpec},
    };

    use super::ArchiveKind;

    impl ArchiveKind {
        const fn override_variable(self) -> &'static str {
            match self {
                Self::Rar => "LEAFTURN_RAR_WORKER",
                Self::SevenZip => "LEAFTURN_7Z_WORKER",
                Self::Tar => "LEAFTURN_TAR_WORKER",
                Self::Lha => "LEAFTURN_LHA_WORKER",
            }
        }

        const fn provider_id(self) -> &'static str {
            match self {
                Self::Rar => "org.leafturn.rar",
                Self::SevenZip => "org.leafturn.7z",
                Self::Tar => "org.leafturn.tar",
                Self::Lha => "org.leafturn.lha",
            }
        }

        const fn worker_argument(self) -> Option<&'static str> {
            match self {
                Self::Rar => None,
                Self::SevenZip => Some("--7z"),
                Self::Tar => Some("--tar"),
                Self::Lha => Some("--lha"),
            }
        }
    }

    pub(super) fn discover(
        kind: ArchiveKind,
        required: bool,
    ) -> Result<Box<dyn FormatProvider>, String> {
        let program = program(
            kind,
            std::env::var_os(kind.override_variable()),
            std::env::current_exe(),
        )?;
        Ok(Box::new(ArchivePack::new(kind, program, required)))
    }

    fn program(
        kind: ArchiveKind,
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
                "{} needs the archive pack at {}. Set {} to its path.",
                kind.name(),
                program.display(),
                kind.override_variable()
            ));
        }
        program.canonicalize().map_err(|error| error.to_string())
    }

    struct ArchivePack {
        kind: ArchiveKind,
        info: ProviderInfo,
        program: PathBuf,
        required: bool,
        worker: Option<Result<WorkerProvider, ProviderError>>,
    }

    impl ArchivePack {
        fn new(kind: ArchiveKind, program: PathBuf, required: bool) -> Self {
            Self {
                kind,
                info: ProviderInfo {
                    id: kind.provider_id().into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                    media: vec![MediaClass::Archive],
                    extensions: kind.extensions().into_iter().map(str::to_owned).collect(),
                },
                program,
                required,
                worker: None,
            }
        }
    }

    impl FormatProvider for ArchivePack {
        fn info(&self) -> &ProviderInfo {
            &self.info
        }

        fn probe(&mut self, head: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
            let access = match self.kind {
                ArchiveKind::Rar
                    if head.starts_with(b"Rar!\x1a\x07\x00")
                        || head.starts_with(b"Rar!\x1a\x07\x01\x00") =>
                {
                    AccessClass::Forward
                }
                ArchiveKind::SevenZip if head.starts_with(b"7z\xbc\xaf\x27\x1c") => {
                    AccessClass::SolidGroup
                }
                ArchiveKind::Tar if archive_head::tar(head) => AccessClass::Forward,
                ArchiveKind::Lha if archive_head::lha(head) => AccessClass::Forward,
                _ => return Ok(ProbeResult::NOT_MINE),
            };
            Ok(ProbeResult {
                score: 100,
                media: MediaClass::Archive,
                access,
            })
        }

        fn open(&mut self, source: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
            let worker = self.worker.get_or_insert_with(|| {
                let started = start(self.kind, &self.program);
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
        kind: ArchiveKind,
        program: &std::path::Path,
    ) -> Result<WorkerProvider, ProviderError> {
        let mut spec = WorkerSpec::new(program.to_owned());
        spec.arena_bytes = u64::from(MEMBER_BYTES);
        spec.archive_checkpoints = matches!(kind, ArchiveKind::SevenZip | ArchiveKind::Rar);
        if let Some(argument) = kind.worker_argument() {
            spec.args.push(argument.into());
        }
        let worker = WorkerProvider::start(spec).map_err(|error| {
            ProviderError::DependencyMissing(format!(
                "could not start archive pack at {} — {error}",
                program.display()
            ))
        })?;
        if worker.info().id != kind.provider_id() {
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
                program(ArchiveKind::Rar, None, Ok(executable.clone()))
                    .unwrap_err()
                    .contains("lt-archive-worker")
            );
            std::fs::write(&worker, []).unwrap();
            assert_eq!(
                program(ArchiveKind::SevenZip, None, Ok(executable)),
                Ok(worker.canonicalize().unwrap())
            );
            assert_eq!(
                program(
                    ArchiveKind::SevenZip,
                    Some(worker.clone().into_os_string()),
                    Ok(PathBuf::new())
                ),
                Ok(worker.canonicalize().unwrap())
            );
            assert!(
                program(
                    ArchiveKind::SevenZip,
                    None,
                    Err(std::io::Error::other("no executable path"))
                )
                .is_err()
            );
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
            let sevenz =
                include_bytes!("../../../workers/lt-archive-worker/tests/fixtures/solid.cb7");
            zip.add(MemberSpec::stored(b"chapter.cb7"), sevenz).unwrap();
            zip.finish(b"", Zip64::Auto).unwrap();
            let mut archives = crate::Registry::default();
            let zip_options = ZipOptions::default();
            archives.register_zip(&zip_options).unwrap();
            let broken_pack = |kind, required| -> Result<Box<dyn FormatProvider>, String> {
                Ok(Box::new(ArchivePack::new(
                    kind,
                    PathBuf::from("/bin/true"),
                    required,
                )))
            };
            crate::archive::register_workers_with(&mut archives, &path, &zip_options, broken_pack)
                .unwrap();
            assert!(archives.supports_extension(MediaClass::Archive, "cbr"));
            assert!(archives.supports_extension(MediaClass::Archive, "cb7"));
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
            crate::archive::register_workers_with(
                &mut archives,
                &rar_path,
                &zip_options,
                broken_pack,
            )
            .unwrap();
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
        fn probing_sevenz_selects_the_solid_group_worker_without_starting_it() {
            let mut provider =
                ArchivePack::new(ArchiveKind::SevenZip, PathBuf::from("missing-pack"), true);
            assert_eq!(provider.info().id, "org.leafturn.7z");
            assert_eq!(provider.info().extensions, ["7z", "cb7"]);
            assert_eq!(
                provider.probe(b"PK\x03\x04", Some("chapter.cb7")).unwrap(),
                ProbeResult::NOT_MINE
            );
            assert_eq!(
                provider
                    .probe(b"7z\xbc\xaf\x27\x1c", Some("chapter.cb7"))
                    .unwrap()
                    .access,
                AccessClass::SolidGroup
            );
            assert!(provider.worker.is_none());
        }

        #[test]
        fn probing_tar_and_lha_checks_bytes_without_starting_the_packs() {
            let mut tar = [0; 512];
            tar[0] = b'a';
            tar[148..156].copy_from_slice(b"000541\0 ");
            let lha =
                include_bytes!("../../../workers/lt-archive-worker/tests/fixtures/lh5-pages.lzh");
            for (kind, name, head, id, argument) in [
                (
                    ArchiveKind::Tar,
                    "chapter.cbt",
                    tar.as_slice(),
                    "org.leafturn.tar",
                    "--tar",
                ),
                (
                    ArchiveKind::Lha,
                    "chapter.lzh",
                    lha.as_slice(),
                    "org.leafturn.lha",
                    "--lha",
                ),
            ] {
                let mut provider = ArchivePack::new(kind, PathBuf::from("missing-pack"), true);
                assert_eq!(provider.info().id, id);
                assert_eq!(kind.worker_argument(), Some(argument));
                assert_eq!(
                    provider.probe(head, Some(name)).unwrap().access,
                    AccessClass::Forward
                );
                assert_eq!(
                    provider.probe(b"PK\x03\x04", Some(name)).unwrap(),
                    ProbeResult::NOT_MINE
                );
                assert!(provider.worker.is_none());
            }
        }

        #[test]
        fn probing_rar_and_cbr_does_not_start_the_pack() {
            let mut provider =
                ArchivePack::new(ArchiveKind::Rar, PathBuf::from("missing-pack"), true);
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
    fn only_direct_worker_archives_require_their_pack() {
        let directory = tempfile::tempdir().unwrap();
        let folder = directory.path().join("folder.rar");
        std::fs::create_dir(&folder).unwrap();
        let mut registry = Registry::default();
        let missing = |_, _| Err("archive pack unavailable".into());
        let zip = ZipOptions::default();
        assert_eq!(
            register_workers_with(&mut registry, &folder, &zip, missing),
            Ok(())
        );
        assert_eq!(
            register_workers_with(
                &mut registry,
                &directory.path().join("book.cbz"),
                &zip,
                missing
            ),
            Ok(())
        );
        for name in [
            "book.RAR", "book.cbr", "book.7Z", "book.cb7", "book.tar", "book.CBT", "book.lha",
            "book.LZH",
        ] {
            assert_eq!(
                register_workers_with(&mut registry, &directory.path().join(name), &zip, missing),
                Err("archive pack unavailable".into())
            );
        }
        let zip = ZipOptions {
            extensions: vec!["7z".to_owned(), "tar".to_owned()],
            ..zip
        };
        for name in ["custom.7z", "custom.tar"] {
            assert_eq!(
                register_workers_with(&mut registry, &directory.path().join(name), &zip, missing),
                Ok(())
            );
        }
    }
}
