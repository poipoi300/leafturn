//! Provider registration, probing and deterministic selection (PLAN §6.2).
//!
//! Candidates order by user pin, probe score, user priority, first-party
//! before a shared plugin, built-in before any other executor, then provider
//! ID, so the choice is stable across machines and
//! registration orders. Priority is a user setting, never provider-declared:
//! a plugin overtakes a built-in only by scoring strictly higher or by an
//! explicit user choice.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use lt_format_api::{
    ByteSource, FormatProvider, MAX_PROBE_HEAD, MediaClass, ProbeResult, ProviderError,
    ProviderInfo, Session,
};
use lt_provider_zip::{NamePolicy, ZipProvider};

use crate::book::ZipOptions;

/// How a provider executes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Executor {
    /// Compiled into the application.
    Builtin,
    /// A Wasmtime component.
    Wasm,
    /// A supervised native worker process.
    Worker,
}

/// One registered provider.
pub struct Registration {
    /// The provider.
    pub provider: Box<dyn FormatProvider>,
    /// How it runs.
    pub executor: Executor,
    /// User priority; higher wins after score.
    pub priority: i32,
}

/// A registered provider: its identity, read once and kept beside the lock
/// its calls take, so asking what it handles never waits for a call.
#[derive(Clone)]
struct Entry {
    info: ProviderInfo,
    registration: Arc<Mutex<Registration>>,
    /// A plugin, which a first-party provider outranks on a tie however
    /// either runs.
    plugin: bool,
}

impl Entry {
    fn new(registration: Registration, plugin: bool) -> Self {
        Self {
            info: registration.provider.info().clone(),
            registration: Arc::new(Mutex::new(registration)),
            plugin,
        }
    }
}

/// One plugin instance that several registries share: each calls the
/// same instance, one call at a time. On a tie it ranks after every
/// provider registered with [`Registry::register`], including the
/// first-party ones that run as workers.
#[derive(Clone)]
pub struct SharedProvider(Entry);

impl SharedProvider {
    /// Shares `registration`.
    #[must_use]
    pub fn new(registration: Registration) -> Self {
        Self(Entry::new(registration, true))
    }

    /// The provider's identity, as it reported it when shared.
    #[must_use]
    pub fn info(&self) -> &ProviderInfo {
        &self.0.info
    }
}

impl std::fmt::Debug for SharedProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_tuple("SharedProvider")
            .field(&self.0.info.id)
            .finish()
    }
}

/// Which "Open with" choice ranks a candidate, strongest last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pin {
    /// No choice names it.
    #[default]
    None,
    /// The user picked it for the source's extension.
    Extension,
    /// The user picked it for this book.
    Book,
}

/// A provider that claimed the bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// Provider ID.
    pub id: String,
    /// Its verdict.
    pub probe: ProbeResult,
    /// The user's choice that names it, which outranks any score.
    pub pinned: Pin,
    /// User priority.
    pub priority: i32,
    /// How it runs.
    pub executor: Executor,
    /// Whether it is a shared plugin rather than a first-party provider.
    pub plugin: bool,
}

impl Candidate {
    fn key(&self) -> impl Ord + '_ {
        (
            Reverse(self.pinned),
            Reverse(self.probe.score),
            Reverse(self.priority),
            self.plugin,
            self.executor != Executor::Builtin,
            self.id.as_str(),
        )
    }
}

/// Registration failures.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// Two providers claim one ID; neither is chosen silently.
    #[error("provider {0} is already registered")]
    Duplicate(String),
    /// A shared provider panicked during an earlier call, so its state
    /// cannot be trusted and no registry takes it again.
    #[error("provider {0} stopped after it panicked")]
    Poisoned(String),
}

/// Why no provider opened a source.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum OpenFailure {
    /// No enabled provider claimed the bytes.
    #[error("no provider recognises the source")]
    NoCandidate,
    /// The head could not be read.
    #[error("reading the head failed: {0}")]
    Head(ProviderError),
    /// The first candidate that failed with something other than
    /// `unsupported`, or the last `unsupported`.
    #[error("{id} failed: {error}")]
    Provider {
        /// The provider that failed.
        id: String,
        /// Its error.
        error: ProviderError,
    },
}

pub(crate) enum OpenAttempt<E> {
    Provider(ProviderError),
    Terminal(E),
}

/// The set of installed providers.
#[derive(Default)]
pub struct Registry {
    /// Extension, source size and presentation settings for still images.
    pub still_policy: crate::still::StillPolicy,
    entries: BTreeMap<String, Entry>,
    pins: BTreeMap<String, String>,
    book_pin: Option<String>,
    probe_failures: Vec<(String, ProviderError)>,
    pub(crate) zip_names: Option<NamePolicy>,
    pub(crate) zip_medium: Option<crate::source::Medium>,
    pub(crate) zip_nested: Option<lt_core::archive_budget::NestedArchiveLimits>,
    pub(crate) zip_indexing: Option<crate::book::ZipIndexing>,
}

impl Registry {
    /// Installs the built-in ZIP provider and its local book reader policy.
    ///
    /// # Errors
    ///
    /// Returns a duplicate ID if a provider was already registered under that ID.
    pub fn register_zip(&mut self, options: &ZipOptions) -> Result<(), RegistryError> {
        if !options.enabled {
            return Ok(());
        }
        let extensions = options
            .extensions
            .iter()
            .map(|extension| extension.trim_start_matches('.').to_owned())
            .collect();
        self.register(Registration {
            provider: Box::new(ZipProvider::with_extensions(options.names, extensions)),
            executor: Executor::Builtin,
            priority: 0,
        })?;
        self.zip_names = Some(options.names);
        self.zip_medium.clone_from(&options.medium);
        self.zip_nested = Some(options.nested);
        self.zip_indexing = Some(crate::book::ZipIndexing {
            budget: options.index_budget,
            spill_dir: options.spill_dir.clone(),
        });
        Ok(())
    }

    /// Keeps the archive configuration and stateful providers alive for a ZIP
    /// preview whose full listing may discover an inner archive later.
    pub(crate) fn archive_snapshot(&self) -> Self {
        Self {
            entries: self
                .entries
                .iter()
                .filter(|(_, entry)| entry.info.media.contains(&MediaClass::Archive))
                .map(|(id, entry)| (id.clone(), entry.clone()))
                .collect(),
            still_policy: self.still_policy.clone(),
            pins: self.pins.clone(),
            book_pin: self.book_pin.clone(),
            zip_names: self.zip_names,
            zip_medium: self.zip_medium.clone(),
            zip_nested: self.zip_nested,
            zip_indexing: self.zip_indexing.clone(),
            probe_failures: Vec::new(),
        }
    }

    pub(crate) fn archive_extensions(&self) -> Vec<String> {
        let mut extensions = Vec::new();
        for entry in self.entries.values() {
            let info = &entry.info;
            if info.media.contains(&MediaClass::Archive) {
                extensions.extend(info.extensions.iter().cloned());
            }
        }
        extensions
    }

    /// Adds a provider under its own ID.
    ///
    /// # Errors
    ///
    /// [`RegistryError::Duplicate`] when the ID is taken.
    pub fn register(&mut self, registration: Registration) -> Result<(), RegistryError> {
        let entry = Entry::new(registration, false);
        let id = entry.info.id.clone();
        if self.entries.contains_key(&id) {
            return Err(RegistryError::Duplicate(id));
        }
        self.entries.insert(id, entry);
        Ok(())
    }

    /// Adds a provider that other registries share. Adding it never waits
    /// for a call in progress.
    ///
    /// # Errors
    ///
    /// [`RegistryError::Duplicate`] when the ID is taken, and
    /// [`RegistryError::Poisoned`] when a call into it panicked.
    pub fn register_shared(&mut self, provider: &SharedProvider) -> Result<(), RegistryError> {
        let id = &provider.0.info.id;
        if provider.0.registration.is_poisoned() {
            return Err(RegistryError::Poisoned(id.clone()));
        }
        if self.entries.contains_key(id) {
            return Err(RegistryError::Duplicate(id.clone()));
        }
        self.entries.insert(id.clone(), provider.0.clone());
        Ok(())
    }

    /// Pins `id` for names ending in `.extension` (case-insensitive).
    pub fn pin(&mut self, extension: &str, id: &str) {
        self.pins.insert(extension.to_ascii_lowercase(), id.into());
    }

    /// Replaces every extension pin with `pins`, as `(extension, id)`.
    pub fn set_pins<'a>(&mut self, pins: impl IntoIterator<Item = (&'a str, &'a str)>) {
        self.pins.clear();
        for (extension, id) in pins {
            self.pin(extension, id);
        }
    }

    /// Pins `id` for every source this registry opens, ahead of the
    /// extension pin: the user's "Open with" choice for one book. `None`
    /// clears it.
    pub fn pin_book(&mut self, id: Option<&str>) {
        self.book_pin = id.map(str::to_owned);
    }

    /// Every registered provider's identity, as it reported it when
    /// registered, in ID order whatever order they were registered in.
    pub fn providers(&self) -> impl Iterator<Item = &ProviderInfo> {
        self.entries.values().map(|entry| &entry.info)
    }

    /// The identity of the registered provider with `id`, as it reported it
    /// when registered. Asking never waits for a call into it.
    #[must_use]
    pub fn info(&self, id: &str) -> Option<&ProviderInfo> {
        self.entries.get(id).map(|entry| &entry.info)
    }

    /// The registered provider with `id`, unless a call into it panicked.
    pub fn provider_mut(&mut self, id: &str) -> Option<MutexGuard<'_, Registration>> {
        self.entries
            .get(id)
            .and_then(|entry| entry.registration.lock().ok())
    }

    /// Probe failures since the last call, for "Open with" diagnostics.
    pub fn take_probe_failures(&mut self) -> Vec<(String, ProviderError)> {
        std::mem::take(&mut self.probe_failures)
    }

    /// Whether an installed provider lists this extension for the media class.
    #[must_use]
    pub fn supports_extension(&self, media: MediaClass, extension: &str) -> bool {
        if media == MediaClass::Still && self.still_policy.excluded(extension) {
            return false;
        }
        let added = media == MediaClass::Still && self.still_policy.added(extension);
        self.entries.values().any(|entry| {
            let info = &entry.info;
            info.media.contains(&media)
                && (added
                    || info
                        .extensions
                        .iter()
                        .any(|ext| ext.eq_ignore_ascii_case(extension)))
        })
    }

    /// Probes every provider and orders those that claim `head`.
    pub fn candidates(&mut self, head: &[u8], name_hint: Option<&str>) -> Vec<Candidate> {
        let head = &head[..head.len().min(MAX_PROBE_HEAD)];
        let extension = name_hint
            .and_then(|name| name.rsplit(['/', '\\']).next())
            .and_then(|name| name.rsplit_once('.'))
            .map(|(_, ext)| ext);
        let exclude_still = extension.is_some_and(|ext| self.still_policy.excluded(ext));
        let extension_pin = extension.and_then(|ext| self.pins.get(&ext.to_ascii_lowercase()));
        let mut candidates = Vec::new();
        for (id, entry) in &self.entries {
            // A provider that panicked in a call, here or through another
            // registry sharing it, is not called again.
            let Ok(mut registration) = entry.registration.lock() else {
                self.probe_failures
                    .push((id.clone(), ProviderError::WorkerGone));
                continue;
            };
            match registration.provider.probe(head, name_hint) {
                // An excluded image extension excludes its animations too.
                Ok(probe)
                    if probe.score > 0
                        && !(exclude_still
                            && matches!(
                                probe.media,
                                MediaClass::Still | MediaClass::AnimatedRaster
                            )) =>
                {
                    candidates.push(Candidate {
                        id: id.clone(),
                        probe,
                        pinned: if self.book_pin.as_ref() == Some(id) {
                            Pin::Book
                        } else if extension_pin == Some(id) {
                            Pin::Extension
                        } else {
                            Pin::None
                        },
                        priority: registration.priority,
                        executor: registration.executor,
                        plugin: entry.plugin,
                    })
                }
                Ok(_) => {}
                Err(error) => self.probe_failures.push((id.clone(), error)),
            }
        }
        candidates.sort_by(|a, b| a.key().cmp(&b.key()));
        candidates
    }

    /// Opens the source with the first candidate that does not answer
    /// `unsupported`. `source` is called once per attempt.
    ///
    /// # Errors
    ///
    /// [`OpenFailure`] describing why nothing opened it.
    pub fn open(
        &mut self,
        name_hint: Option<&str>,
        source: impl FnMut() -> Box<dyn ByteSource>,
    ) -> Result<(Candidate, Box<dyn Session>), OpenFailure> {
        self.open_using(name_hint, source, |_, _, provider, source| {
            provider.open(source).map_err(OpenAttempt::Provider)
        })
    }

    pub(crate) fn open_using<T, E: From<OpenFailure>>(
        &mut self,
        name_hint: Option<&str>,
        mut source: impl FnMut() -> Box<dyn ByteSource>,
        mut open: impl FnMut(
            &Candidate,
            &[u8],
            &mut dyn FormatProvider,
            Box<dyn ByteSource>,
        ) -> Result<T, OpenAttempt<E>>,
    ) -> Result<(Candidate, T), E> {
        let mut head = vec![0; MAX_PROBE_HEAD];
        let read = source()
            .read_at(0, &mut head)
            .map_err(|error| OpenFailure::Head(error.into()))?;
        head.truncate(read);
        let mut last = OpenFailure::NoCandidate;
        for candidate in self.candidates(&head, name_hint) {
            // It panicked in another thread since it was probed.
            let Some(mut registration) = self.provider_mut(&candidate.id) else {
                last = OpenFailure::Provider {
                    id: candidate.id,
                    error: ProviderError::WorkerGone,
                };
                continue;
            };
            match open(&candidate, &head, &mut *registration.provider, source()) {
                Ok(session) => return Ok((candidate, session)),
                Err(OpenAttempt::Provider(ProviderError::Unsupported)) => {
                    last = OpenFailure::Provider {
                        id: candidate.id,
                        error: ProviderError::Unsupported,
                    };
                }
                Err(OpenAttempt::Terminal(error)) => return Err(error),
                Err(OpenAttempt::Provider(error)) => {
                    return Err(OpenFailure::Provider {
                        id: candidate.id,
                        error,
                    }
                    .into());
                }
            }
        }
        Err(last.into())
    }
}

#[cfg(test)]
mod tests {
    use lt_format_api::{AccessClass, MediaClass, ProviderInfo, ReadError};

    use super::*;
    use crate::source::MemorySource;

    struct Fake {
        info: ProviderInfo,
        score: u8,
        open: Result<(), ProviderError>,
        probe_error: bool,
    }

    struct Opened;
    impl Session for Opened {
        fn describe(&mut self) -> Result<lt_format_api::Description, ProviderError> {
            Err(ProviderError::Unsupported)
        }
        fn decode(
            &mut self,
            _: &lt_format_api::DecodeRequest,
            _: &mut dyn lt_format_api::FrameSink,
        ) -> Result<(), ProviderError> {
            Err(ProviderError::Unsupported)
        }
    }

    impl FormatProvider for Fake {
        fn info(&self) -> &ProviderInfo {
            &self.info
        }
        fn probe(&mut self, head: &[u8], _: Option<&str>) -> Result<ProbeResult, ProviderError> {
            assert!(head.len() <= MAX_PROBE_HEAD);
            if self.probe_error {
                return Err(ProviderError::WorkerGone);
            }
            Ok(ProbeResult {
                score: self.score,
                media: MediaClass::Still,
                access: AccessClass::Random,
            })
        }
        fn open(&mut self, _: Box<dyn ByteSource>) -> Result<Box<dyn Session>, ProviderError> {
            self.open
                .clone()
                .map(|()| Box::new(Opened) as Box<dyn Session>)
        }
    }

    fn fake(id: &str, score: u8, executor: Executor, priority: i32) -> Registration {
        Registration {
            provider: Box::new(Fake {
                info: ProviderInfo {
                    id: id.into(),
                    version: "1".into(),
                    media: vec![MediaClass::Still],
                    extensions: Vec::new(),
                },
                score,
                open: Ok(()),
                probe_error: false,
            }),
            executor,
            priority,
        }
    }

    fn order(registry: &mut Registry, name: Option<&str>) -> Vec<String> {
        registry
            .candidates(&[0; 16], name)
            .into_iter()
            .map(|candidate| candidate.id)
            .collect()
    }

    fn permutations(items: &[usize]) -> Vec<Vec<usize>> {
        if items.len() <= 1 {
            return vec![items.to_vec()];
        }
        (0..items.len())
            .flat_map(|first| {
                let mut rest = items.to_vec();
                let head = rest.remove(first);
                permutations(&rest).into_iter().map(move |mut tail| {
                    tail.insert(0, head);
                    tail
                })
            })
            .collect()
    }

    #[test]
    fn registries_share_one_instance_and_refuse_a_taken_or_poisoned_one() {
        let shared = SharedProvider::new(fake("org.example.a", 40, Executor::Wasm, 0));
        assert_eq!(shared.info().id, "org.example.a");
        assert_eq!(format!("{shared:?}"), "SharedProvider(\"org.example.a\")");
        let mut first = Registry::default();
        let mut second = Registry::default();
        first.register_shared(&shared).unwrap();
        second.register_shared(&shared).unwrap();
        assert_eq!(order(&mut first, None), ["org.example.a"]);
        // A change made through one registry is the other's instance too.
        first.provider_mut("org.example.a").unwrap().priority = 7;
        assert_eq!(second.candidates(&[0; 4], None)[0].priority, 7);
        assert_eq!(
            first.register_shared(&shared),
            Err(RegistryError::Duplicate("org.example.a".into()))
        );
        let mut taken = Registry::default();
        taken
            .register(fake("org.example.a", 1, Executor::Builtin, 0))
            .unwrap();
        assert_eq!(
            taken.register_shared(&shared),
            Err(RegistryError::Duplicate("org.example.a".into()))
        );

        // A call in progress holds the instance. Adding it to another
        // registry and asking what it handles do not take that lock, or this
        // thread, which holds it, would wait for itself forever.
        let busy = shared.0.registration.lock().unwrap();
        let mut third = Registry::default();
        third.register_shared(&shared).unwrap();
        assert!(!third.supports_extension(MediaClass::Still, "png"));
        assert!(third.archive_extensions().is_empty());
        assert_eq!(third.archive_snapshot().entries.len(), 0);
        assert_eq!(third.info("org.example.a"), Some(shared.info()));
        assert_eq!(third.info("org.example.absent"), None);
        drop(busy);

        let panicked = shared.clone();
        std::thread::spawn(move || {
            let _held = panicked.0.registration.lock().unwrap();
            panic!("a provider call panicked");
        })
        .join()
        .unwrap_err();
        let error = Registry::default().register_shared(&shared).unwrap_err();
        assert_eq!(error, RegistryError::Poisoned("org.example.a".into()));
        assert_eq!(
            error.to_string(),
            "provider org.example.a stopped after it panicked"
        );
        // Registries that already hold it stop calling it, and still know
        // what it was.
        assert!(first.provider_mut("org.example.a").is_none());
        assert_eq!(first.info("org.example.a"), Some(shared.info()));
        assert!(first.candidates(&[0; 4], None).is_empty());
        assert_eq!(
            first.take_probe_failures(),
            [("org.example.a".to_owned(), ProviderError::WorkerGone)]
        );
        let opened = first.open(None, || Box::new(MemorySource(vec![0; 4].into())));
        assert_eq!(opened.err(), Some(OpenFailure::NoCandidate));
    }

    #[test]
    fn selection_is_independent_of_registration_order() {
        let specs = [
            ("b.plugin", 50, Executor::Wasm, 0),
            ("a.plugin", 50, Executor::Wasm, 0),
            ("z.builtin", 50, Executor::Builtin, 0),
            ("high.plugin", 80, Executor::Worker, 0),
            ("loved.plugin", 50, Executor::Wasm, 5),
            ("none.plugin", 0, Executor::Wasm, 9),
        ];
        let expected = [
            "high.plugin",
            "loved.plugin",
            "z.builtin",
            "a.plugin",
            "b.plugin",
        ];
        for permutation in permutations(&[0, 1, 2, 3, 4, 5]) {
            let mut registry = Registry::default();
            for index in permutation {
                let (id, score, executor, priority) = specs[index];
                registry
                    .register(fake(id, score, executor, priority))
                    .unwrap();
            }
            assert_eq!(order(&mut registry, None), expected);
        }
    }

    #[test]
    fn first_party_workers_keep_a_tie_against_plugins_and_lose_to_a_higher_score() {
        // The SVG, scene and video page providers run as workers on Linux.
        for first_party in [
            "org.leafturn.image.svg",
            "org.leafturn.scene",
            "org.leafturn.media.ffmpeg",
        ] {
            let mut registry = Registry::default();
            registry
                .register(fake(first_party, 100, Executor::Worker, 0))
                .unwrap();
            // Both sort first by ID, and one even claims the built-in executor.
            for (plugin, executor) in [
                ("com.example.pages", Executor::Wasm),
                ("com.example.builtin", Executor::Builtin),
            ] {
                registry
                    .register_shared(&SharedProvider::new(fake(plugin, 100, executor, 0)))
                    .unwrap();
            }
            assert_eq!(
                order(&mut registry, None),
                [first_party, "com.example.builtin", "com.example.pages"]
            );
            registry
                .register_shared(&SharedProvider::new(fake(
                    "com.example.better",
                    101,
                    Executor::Wasm,
                    0,
                )))
                .unwrap();
            assert_eq!(order(&mut registry, None)[0], "com.example.better");
        }
    }

    #[test]
    fn a_pin_beats_a_higher_score_for_its_extension_only() {
        let mut registry = Registry::default();
        registry
            .register(fake("org.builtin", 100, Executor::Builtin, 0))
            .unwrap();
        registry
            .register(fake("user.plugin", 10, Executor::Wasm, 0))
            .unwrap();
        registry.pin("PNG", "user.plugin");
        assert_eq!(
            order(&mut registry, Some("Page.Png")),
            ["user.plugin", "org.builtin"]
        );
        assert_eq!(
            order(&mut registry, Some("page.jpg")),
            ["org.builtin", "user.plugin"]
        );
        assert_eq!(
            order(&mut registry, Some("noextension")),
            ["org.builtin", "user.plugin"]
        );
    }

    #[test]
    fn a_book_pin_comes_first_then_the_extension_pin_then_scores() {
        let mut registry = Registry::default();
        for (id, score) in [("org.builtin", 100), ("ext.plugin", 10), ("book.plugin", 5)] {
            registry
                .register(fake(id, score, Executor::Wasm, 0))
                .unwrap();
        }
        registry.pin("png", "ext.plugin");
        registry.pin_book(Some("book.plugin"));
        // The extension pin still applies when the book's provider does
        // not open a page.
        assert_eq!(
            order(&mut registry, Some("page.PNG")),
            ["book.plugin", "ext.plugin", "org.builtin"]
        );
        assert_eq!(
            order(&mut registry, None),
            ["book.plugin", "org.builtin", "ext.plugin"]
        );
        registry.pin_book(None);
        assert_eq!(order(&mut registry, Some("page.png"))[0], "ext.plugin");

        // Replacing the pins drops those not given again.
        registry.set_pins([("JPG", "ext.plugin")]);
        assert_eq!(order(&mut registry, Some("page.png"))[0], "org.builtin");
        assert_eq!(order(&mut registry, Some("page.jpg"))[0], "ext.plugin");
        registry.set_pins([]);
        assert_eq!(order(&mut registry, Some("page.jpg"))[0], "org.builtin");
    }

    #[test]
    fn duplicate_ids_are_refused() {
        let mut registry = Registry::default();
        registry
            .register(fake("x", 1, Executor::Builtin, 0))
            .unwrap();
        assert_eq!(
            registry.register(fake("x", 1, Executor::Wasm, 0)),
            Err(RegistryError::Duplicate("x".into()))
        );
        assert_eq!(
            registry.provider_mut("x").map(|entry| entry.executor),
            Some(Executor::Builtin)
        );
    }

    #[test]
    fn providers_lists_every_registration_by_id_whatever_the_order() {
        let shared = SharedProvider::new(fake("org.example.plugin", 1, Executor::Wasm, 0));
        let mut registry = Registry::default();
        registry
            .register(fake("org.example.b", 1, Executor::Worker, 0))
            .unwrap();
        registry.register_shared(&shared).unwrap();
        registry
            .register(fake("org.example.a", 1, Executor::Builtin, 0))
            .unwrap();
        let ids: Vec<_> = registry.providers().map(|info| info.id.as_str()).collect();
        assert_eq!(
            ids,
            ["org.example.a", "org.example.b", "org.example.plugin"]
        );
        assert!(Registry::default().providers().next().is_none());
    }

    #[test]
    fn failing_probes_are_skipped_and_reported() {
        let mut registry = Registry::default();
        let mut broken = fake("broken", 99, Executor::Wasm, 0);
        broken.provider = Box::new(Fake {
            info: ProviderInfo {
                id: "broken".into(),
                version: "1".into(),
                media: Vec::new(),
                extensions: Vec::new(),
            },
            score: 99,
            open: Ok(()),
            probe_error: true,
        });
        registry.register(broken).unwrap();
        registry
            .register(fake("ok", 1, Executor::Builtin, 0))
            .unwrap();
        assert_eq!(order(&mut registry, None), ["ok"]);
        assert_eq!(
            registry.take_probe_failures(),
            [("broken".to_string(), ProviderError::WorkerGone)]
        );
        assert!(registry.take_probe_failures().is_empty());
    }

    fn with_open(id: &str, score: u8, open: Result<(), ProviderError>) -> Registration {
        let mut registration = fake(id, score, Executor::Wasm, 0);
        registration.provider = Box::new(Fake {
            info: ProviderInfo {
                id: id.into(),
                version: "1".into(),
                media: Vec::new(),
                extensions: Vec::new(),
            },
            score,
            open,
            probe_error: false,
        });
        registration
    }

    fn memory() -> Box<dyn ByteSource> {
        Box::new(MemorySource(vec![0; 100_000].into()))
    }

    #[test]
    fn unsupported_falls_through_and_other_errors_stop() {
        let mut registry = Registry::default();
        registry
            .register(with_open("first", 90, Err(ProviderError::Unsupported)))
            .unwrap();
        registry.register(with_open("second", 80, Ok(()))).unwrap();
        let (candidate, _) = registry.open(None, memory).unwrap();
        assert_eq!(candidate.id, "second");

        let mut registry = Registry::default();
        registry
            .register(with_open(
                "first",
                90,
                Err(ProviderError::Corrupt("x".into())),
            ))
            .unwrap();
        registry.register(with_open("second", 80, Ok(()))).unwrap();
        let failure = registry.open(None, memory).err().unwrap();
        assert_eq!(
            failure,
            OpenFailure::Provider {
                id: "first".into(),
                error: ProviderError::Corrupt("x".into())
            }
        );

        let mut registry = Registry::default();
        registry
            .register(with_open("only", 90, Err(ProviderError::Unsupported)))
            .unwrap();
        let failure = registry.open(None, memory).err().unwrap();
        assert_eq!(
            failure,
            OpenFailure::Provider {
                id: "only".into(),
                error: ProviderError::Unsupported
            }
        );
        assert_eq!(
            Registry::default().open(None, memory).err(),
            Some(OpenFailure::NoCandidate)
        );
    }

    #[test]
    fn an_unreadable_head_fails_the_open() {
        struct Broken;
        impl ByteSource for Broken {
            fn len(&self) -> Option<u64> {
                None
            }
            fn read_at(&self, _: u64, _: &mut [u8]) -> Result<usize, ReadError> {
                Err(ReadError::Io("gone".into()))
            }
        }
        let mut registry = Registry::default();
        registry
            .register(fake("x", 1, Executor::Builtin, 0))
            .unwrap();
        assert_eq!(
            registry.open(None, || Box::new(Broken)).err(),
            Some(OpenFailure::Head(ProviderError::Truncated))
        );
    }
}
