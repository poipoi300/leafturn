//! The plugin manager: what was discovered, how far each plugin is trusted,
//! what the user approved, and what therefore runs.
//!
//! A discovered plugin starts disabled. Enabling it takes a [`Review`] of
//! the exact payload hash and grant the user was shown; the payload is then
//! copied into the store and the approval saved. When the plugin's files
//! later change, or its manifest asks for more, it waits for a new review
//! while the approved copy keeps serving within the approved grant.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use lt_format_api::{MediaClass, ProviderInfo};

use super::PayloadHash;
use super::capability::{Capability, Grant, GrantDiff};
use super::discovery::{
    Discovered, DiscoveryError, RootKind, Roots, Scan, inspect, open_folder, open_regular_in,
    read_optional, scan,
};
use super::discovery::{
    MAX_LICENSE_BYTES, MAX_MANIFEST_BYTES, MAX_PAYLOAD_BYTES, MAX_SIGNATURE_BYTES,
};
use super::index::{FetchPolicy, Index, IndexError, IndexSource, verify_index};
use super::load::Loader;
use super::manifest::{
    LICENSE_FILE, MANIFEST_FILE, PluginKind, SIGNATURE_FILE, valid_extension, valid_payload_name,
};
use super::settings::{Resolved, SettingValue, SettingsSchema, ValueError};
use super::state::{Approval, PluginState, StateError};
use super::store::{Store, StoreError};
use super::trust::{KeyOrigin, TrustError, TrustLevel, TrustStore, Verdict};
use crate::registry::Registry;

/// The namespace kept for first-party providers, the bare ID and every ID
/// under it; a plugin not signed by a key Leafturn ships may not claim it.
const RESERVED_ROOT: &str = "org.leafturn";
const RESERVED_PREFIX: &str = "org.leafturn.";

fn reserved(id: &str) -> bool {
    id == RESERVED_ROOT || id.starts_with(RESERVED_PREFIX)
}

/// Why a discovered plugin cannot be enabled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// It claims the first-party namespace without a signature by a key
    /// Leafturn ships.
    ReservedId,
    /// Its signature does not verify: the manifest changed after signing,
    /// or the signature is broken or legacy.
    BadSignature(String),
    /// A trusted signature over a manifest that does not pin the payload's
    /// hash, so the signature does not cover what would run.
    UnpinnedSignedPayload,
    /// It asks for a capability this host does not provide.
    Unprovided(Capability),
    /// The application does not run plugins of its kind. Native workers
    /// stay off until it opts in with [`ManagerConfig::with_native`].
    NoExecutor(PluginKind),
}

impl Problem {
    /// What the plugin manager says about it.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::ReservedId => format!(
                "Only plugins signed by a key Leafturn ships may use {RESERVED_ROOT} or IDs under {RESERVED_PREFIX}"
            ),
            Self::BadSignature(reason) => format!("The signature does not verify: {reason}"),
            Self::UnpinnedSignedPayload => {
                "The signed manifest does not pin the payload's SHA-256".into()
            }
            Self::Unprovided(capability) => format!(
                "Asks for `{}`, which this version of Leafturn does not provide",
                capability.name()
            ),
            Self::NoExecutor(PluginKind::Native) if cfg!(any(target_os = "macos", windows)) => {
                "Native workers have process isolation only on this platform. Third-party native plugins are disabled.".into()
            }
            Self::NoExecutor(kind) => {
                format!("This Leafturn does not run {} plugins", kind.name())
            }
        }
    }
}

/// How far a discovered plugin is trusted, and what keeps it from running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Assessment {
    pub trust: TrustLevel,
    pub signer: Option<String>,
    pub foreign_signature: bool,
    pub problems: Vec<Problem>,
}

/// Classifies `found` against the trust store and the kinds this
/// application runs.
pub(crate) fn assess(
    found: &Discovered,
    trust: &TrustStore,
    runnable: &[PluginKind],
) -> Assessment {
    let manifest = &found.manifest;
    let mut assessment = Assessment {
        trust: TrustLevel::unsigned(manifest.kind),
        signer: None,
        foreign_signature: false,
        problems: Vec::new(),
    };
    let mut first_party = false;
    if let Some(signature) = &found.signature {
        match trust.verify(&found.manifest_bytes, signature) {
            Verdict::Trusted { name, origin, .. } if manifest.sha256.is_some() => {
                assessment.trust = TrustLevel::Signed;
                assessment.signer = Some(name);
                first_party = origin == KeyOrigin::Bundled;
            }
            Verdict::Trusted { .. } => assessment.problems.push(Problem::UnpinnedSignedPayload),
            Verdict::UnknownKey => assessment.foreign_signature = true,
            Verdict::Invalid(reason) => assessment.problems.push(Problem::BadSignature(reason)),
        }
    }
    // A key the user pinned for one publisher cannot pass its plugins off
    // as Leafturn's own.
    if reserved(&manifest.id) && !first_party {
        assessment.problems.push(Problem::ReservedId);
    }
    assessment.problems.extend(
        manifest
            .requested
            .capabilities()
            .iter()
            .filter(|capability| !capability.provided_for(manifest.kind))
            .map(|capability| Problem::Unprovided(*capability)),
    );
    if !can_run(manifest.kind, runnable) {
        assessment.problems.push(Problem::NoExecutor(manifest.kind));
    }
    assessment
}

/// An enabled plugin whose files changed since approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingReview {
    /// The approved payload.
    pub approved: PayloadHash,
    /// How far the approved payload was trusted when it was approved.
    pub approved_trust: TrustLevel,
    /// What the approved payload may do.
    pub approved_grant: Grant,
    /// Whether the approved copy is still stored and keeps serving.
    pub keeps_running: bool,
    /// Whether the payload changed, not only the request.
    pub payload_changed: bool,
    /// What the new request adds to the approved grant.
    pub added: GrantDiff,
}

/// Whether a provider runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activation {
    /// Off: never enabled, or turned off. Nothing from it runs.
    Disabled,
    /// On, running its current payload within its grant.
    Enabled,
    /// Changed since approval and waiting for review.
    Pending(PendingReview),
    /// Cannot run until its problems are fixed.
    Blocked,
}

/// What a discovered plugin is and asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginDetail {
    /// How its payload executes.
    pub kind: PluginKind,
    /// Its directory.
    pub dir: PathBuf,
    /// The root it was found in.
    pub root: RootKind,
    /// Its payload's SHA-256.
    pub hash: PayloadHash,
    /// Its payload's size.
    pub payload_bytes: u64,
    /// What its manifest requests.
    pub requested: Grant,
    /// Its SPDX license expression.
    pub license: String,
    /// Its description.
    pub description: String,
    /// Who wrote it.
    pub authors: Vec<String>,
    /// Where it comes from, as text.
    pub homepage: Option<String>,
    /// The trusted key that signed it.
    pub signer: Option<String>,
    /// Whether it is signed by a key Leafturn does not trust.
    pub foreign_signature: bool,
    /// Its flat settings.
    pub settings: SettingsSchema,
    /// Why it cannot be enabled.
    pub problems: Vec<Problem>,
}

/// One provider as the plugin manager lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct PluginStatus {
    /// Provider ID.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Version label.
    pub version: String,
    /// How far it is trusted now.
    pub trust: TrustLevel,
    /// Whether it runs.
    pub activation: Activation,
    /// The media classes it opens.
    pub media: Vec<MediaClass>,
    /// Extension hints.
    pub extensions: Vec<String>,
    /// The discovered plugin, or `None` for a built-in provider.
    pub plugin: Option<PluginDetail>,
}

impl PluginStatus {
    /// What the user must be shown, and accept, to enable this plugin as it
    /// is now: its exact payload hash and requested grant. `None` for a
    /// built-in, and while problems keep it, or its update, from being
    /// accepted.
    #[must_use]
    pub fn review(&self) -> Option<Review> {
        let plugin = self.plugin.as_ref()?;
        plugin.problems.is_empty().then(|| Review {
            id: self.id.clone(),
            hash: plugin.hash,
            grant: plugin.requested.clone(),
        })
    }

    /// Whether a provider from this entry serves sources now.
    #[must_use]
    pub fn is_active(&self) -> bool {
        match &self.activation {
            Activation::Enabled => true,
            Activation::Pending(pending) => pending.keeps_running,
            Activation::Disabled | Activation::Blocked => false,
        }
    }
}

/// The payload and grant a user accepted, checked against the plugin's
/// current state when it is applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    /// Provider ID.
    pub id: String,
    /// The payload hash shown.
    pub hash: PayloadHash,
    /// The grant shown.
    pub grant: Grant,
}

impl Review {
    /// A short code for exactly this review: its provider ID, payload hash
    /// and grant. A tool that shows a review in one step and applies it in
    /// another asks for the code back, so the user accepts what was shown
    /// even if the plugin's files changed in between.
    #[must_use]
    pub fn code(&self) -> String {
        let media: Vec<_> = self
            .grant
            .media()
            .iter()
            .map(|class| super::capability::media_name(*class))
            .collect();
        let capabilities: Vec<_> = self
            .grant
            .capabilities()
            .iter()
            .map(|capability| capability.name())
            .collect();
        let text = format!(
            "leafturn-plugin-review-v1\n{}\n{}\n{}\n{}\n{}",
            self.id,
            self.hash,
            media.join(","),
            capabilities.join(","),
            self.grant.memory_mib()
        );
        let mut code = PayloadHash::of(text.as_bytes()).to_string();
        code.truncate(32);
        code
    }
}

/// A provider "Open with" may choose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenWithChoice {
    /// Provider ID.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Its trust level.
    pub trust: TrustLevel,
    /// Whether it lists the extension.
    pub lists_extension: bool,
    /// Whether it is the current choice.
    pub pinned: bool,
}

/// An action the plugin manager refused.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum ManagerError {
    /// The state file could not be read or written.
    #[error(transparent)]
    State(#[from] StateError),
    /// No provider has this ID.
    #[error("no plugin or built-in provider is called {0}")]
    Unknown(String),
    /// A built-in provider has no payload to review.
    #[error("{0} is a built-in provider")]
    Builtin(String),
    /// The plugin has problems that block it.
    #[error("{id} cannot be enabled: {}", .problems.iter().map(Problem::describe).collect::<Vec<_>>().join("; "))]
    Blocked {
        /// Provider ID.
        id: String,
        /// Its problems.
        problems: Vec<Problem>,
    },
    /// The plugin changed after the review was shown.
    #[error("{0} changed since it was reviewed; review it again")]
    Stale(String),
    /// The store could not admit the payload.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A plugin directory to install is unusable.
    #[error(transparent)]
    Discovery(#[from] DiscoveryError),
    /// A key could not be pinned or unpinned.
    #[error(transparent)]
    Trust(#[from] TrustError),
    /// The index was refused.
    #[error(transparent)]
    Index(#[from] IndexError),
    /// A setting value was refused.
    #[error(transparent)]
    Value(#[from] ValueError),
    /// Not a lower-case extension.
    #[error("`{0}` is not a file extension")]
    Extension(String),
    /// An empty book key.
    #[error("a book needs a key")]
    BookKey,
    /// There is no portable or user plugin folder.
    #[error("there is no portable or user plugin folder to install into")]
    NoInstallRoot,
    /// Copying an install failed.
    #[error("installing failed: {0}")]
    Install(String),
    /// Nothing was fetched yet.
    #[error("no plugin index has been fetched")]
    NoIndex,
    /// The index does not list the plugin, or lists another one.
    #[error("{0}")]
    NotInIndex(String),
}

/// Where the manager keeps its files and what the application provides.
#[derive(Clone, Debug)]
pub struct ManagerConfig {
    /// The directories searched.
    pub roots: Roots,
    /// The approved-payload store.
    pub store: Store,
    /// `plugins.toml`; without one, choices last for the session.
    pub state_path: Option<PathBuf>,
    /// The keys the application ships, which alone may sign the index.
    pub bundled_keys: TrustStore,
    /// The built-in providers, which the manager lists and whose IDs no
    /// plugin may take over.
    pub builtins: Vec<ProviderInfo>,
    /// The plugin kinds this application runs.
    pub runnable: Vec<PluginKind>,
}

impl ManagerConfig {
    /// A configuration with no state file, keys or built-ins, running Wasm
    /// plugins where this build can. An application opts in to native
    /// workers with [`Self::with_native`].
    #[must_use]
    pub fn new(roots: Roots, store: Store) -> Self {
        Self {
            roots,
            store,
            state_path: None,
            bundled_keys: TrustStore::default(),
            builtins: Vec::new(),
            runnable: Loader::runnable_kinds()
                .into_iter()
                .filter(|kind| *kind == PluginKind::Wasm)
                .collect(),
        }
    }

    /// Also runs native workers where this build supports host-side confinement.
    #[must_use]
    pub fn with_native(mut self) -> Self {
        self.runnable = Loader::runnable_kinds();
        self
    }
}

/// The plugin manager.
#[derive(Debug)]
pub struct PluginManager {
    config: ManagerConfig,
    state: PluginState,
    trust: TrustStore,
    scan: Scan,
    statuses: Vec<PluginStatus>,
    index: Option<Index>,
}

/// What runs for one active provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActivePayload {
    pub kind: PluginKind,
    pub hash: PayloadHash,
    pub grant: Grant,
    pub trust: TrustLevel,
    /// The plugin directory's copy, which may re-stock the store when it
    /// is the approved payload.
    pub source: Option<PathBuf>,
}

impl PluginManager {
    /// Reads the state file, trusts the bundled and pinned keys, and scans.
    ///
    /// # Errors
    ///
    /// [`ManagerError::State`] when the state file does not read; it is
    /// left untouched. [`ManagerError::Trust`] for a pinned key that does
    /// not read.
    pub fn open(config: ManagerConfig) -> Result<Self, ManagerError> {
        let mut state = match &config.state_path {
            Some(path) => PluginState::load(path)?,
            None => PluginState::default(),
        };
        let mut trust = config.bundled_keys.clone();
        let mut pinned = Vec::new();
        for (name, key) in std::mem::take(&mut state.pinned_keys) {
            match trust.add(&name, &key, KeyOrigin::Pinned) {
                // Kept as its base64 line, which unpinning names.
                Ok(()) => pinned.push((name, trust.keys().last().expect("added").encoded.clone())),
                // A key a later release ships, or one listed twice, is
                // trusted already; the next save drops the extra entry.
                Err(TrustError::Duplicate(_)) => {}
                Err(error) => return Err(error.into()),
            }
        }
        state.pinned_keys = pinned;
        let mut manager = Self {
            config,
            state,
            trust,
            scan: Scan::default(),
            statuses: Vec::new(),
            index: None,
        };
        manager.rescan();
        Ok(manager)
    }

    /// Searches the plugin directories again.
    pub fn rescan(&mut self) {
        self.scan = scan(&self.config.roots);
        self.refresh();
    }

    fn refresh(&mut self) {
        let mut statuses: Vec<_> = self
            .config
            .builtins
            .iter()
            .map(|info| self.builtin_status(info))
            .collect();
        statuses.extend(
            self.scan
                .plugins
                .iter()
                .filter(|found| !self.is_builtin(&found.manifest.id))
                .map(|found| self.plugin_status(found)),
        );
        self.statuses = statuses;
    }

    fn is_builtin(&self, id: &str) -> bool {
        self.config.builtins.iter().any(|info| info.id == id)
    }

    /// Discovered plugins that use a built-in provider's ID. The built-in
    /// keeps the ID, so they are listed here and never run.
    #[must_use]
    pub fn builtin_collisions(&self) -> Vec<&Discovered> {
        self.scan
            .plugins
            .iter()
            .filter(|found| self.is_builtin(&found.manifest.id))
            .collect()
    }

    fn builtin_status(&self, info: &ProviderInfo) -> PluginStatus {
        PluginStatus {
            id: info.id.clone(),
            name: info.id.clone(),
            version: info.version.clone(),
            trust: TrustLevel::Builtin,
            activation: if self.state.disabled_builtins.contains(&info.id) {
                Activation::Disabled
            } else {
                Activation::Enabled
            },
            media: info.media.clone(),
            extensions: info.extensions.clone(),
            plugin: None,
        }
    }

    fn plugin_status(&self, found: &Discovered) -> PluginStatus {
        let manifest = &found.manifest;
        let Assessment {
            trust,
            signer,
            foreign_signature,
            problems,
        } = assess(found, &self.trust, &self.config.runnable);
        let enabled = self
            .state
            .approvals
            .get(&manifest.id)
            .filter(|approval| approval.enabled);
        let activation = match enabled {
            Some(approval)
                if approval.kind == manifest.kind
                    && approval.hash == found.hash
                    && approval.grant.covers(&manifest.requested) =>
            {
                if problems.is_empty() {
                    Activation::Enabled
                } else {
                    Activation::Blocked
                }
            }
            // Every update waits for review, whatever it asks for. The
            // approved copy keeps serving meanwhile, if it is stored and
            // this application runs its kind; the update's problems only
            // keep it from being accepted.
            Some(approval) => Activation::Pending(PendingReview {
                approved: approval.hash,
                approved_trust: approval.trust,
                approved_grant: approval.grant.clone(),
                keeps_running: self.config.store.contains(approval.hash)
                    && can_run(approval.kind, &self.config.runnable),
                payload_changed: approval.hash != found.hash,
                added: approval.grant.expansion(&manifest.requested),
            }),
            None if problems.is_empty() => Activation::Disabled,
            None => Activation::Blocked,
        };
        PluginStatus {
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            trust,
            activation,
            media: manifest.requested.media().to_vec(),
            extensions: manifest.extensions.clone(),
            plugin: Some(PluginDetail {
                kind: manifest.kind,
                dir: found.dir.clone(),
                root: found.root,
                hash: found.hash,
                payload_bytes: found.payload_bytes,
                requested: manifest.requested.clone(),
                license: manifest.license.clone(),
                description: manifest.description.clone(),
                authors: manifest.authors.clone(),
                homepage: manifest.homepage.clone(),
                signer,
                foreign_signature,
                settings: manifest.settings.clone(),
                problems,
            }),
        }
    }

    /// Every provider, built-ins first, then plugins in ID order.
    #[must_use]
    pub fn statuses(&self) -> &[PluginStatus] {
        &self.statuses
    }

    /// The provider called `id`.
    #[must_use]
    pub fn status(&self, id: &str) -> Option<&PluginStatus> {
        self.statuses.iter().find(|status| status.id == id)
    }

    /// The last scan: shadowed, conflicting and invalid directories too.
    #[must_use]
    pub const fn scan(&self) -> &Scan {
        &self.scan
    }

    /// The keys trusted now, bundled and pinned.
    #[must_use]
    pub const fn trust(&self) -> &TrustStore {
        &self.trust
    }

    /// The approval recorded for `id`.
    #[must_use]
    pub fn approval(&self, id: &str) -> Option<&Approval> {
        self.state.approvals.get(id)
    }

    /// Every recorded approval by provider ID, including those whose plugin
    /// is no longer found.
    pub fn approvals(&self) -> impl Iterator<Item = (&str, &Approval)> {
        self.state
            .approvals
            .iter()
            .map(|(id, approval)| (id.as_str(), approval))
    }

    /// What the payload that runs for `id` may do: its grant while it is
    /// enabled, or the approved grant while an update waits. `None` when
    /// nothing runs for it.
    #[must_use]
    pub fn active_grant(&self, id: &str) -> Option<Grant> {
        self.status(id)
            .and_then(|status| self.active(status))
            .map(|active| active.grant)
    }

    /// Active plugins below `signed`, which a banner keeps on screen, each
    /// with the trust level of the payload that runs.
    #[must_use]
    pub fn banner(&self) -> Vec<(&PluginStatus, TrustLevel)> {
        self.statuses
            .iter()
            .filter_map(|status| {
                let active = self.active(status)?;
                active
                    .trust
                    .shows_banner()
                    .then_some((status, active.trust))
            })
            .collect()
    }

    /// What runs for `status`, if anything: its current payload when
    /// enabled, or the approved copy while a change waits for review.
    pub(crate) fn active(&self, status: &PluginStatus) -> Option<ActivePayload> {
        let plugin = status.plugin.as_ref()?;
        match &status.activation {
            Activation::Enabled => Some(ActivePayload {
                kind: plugin.kind,
                hash: plugin.hash,
                grant: plugin.requested.clone(),
                trust: status.trust,
                source: Some(self.found(&status.id)?.payload_path()),
            }),
            Activation::Pending(pending) if pending.keeps_running => {
                let approval = self.state.approvals.get(&status.id)?;
                // The approved copy's signature cannot be checked again.
                // While the files on disk are unsigned, or their signer is
                // no longer trusted, it counts as unsigned and the banner
                // names it.
                let trust = if status.trust.shows_banner() && !approval.trust.shows_banner() {
                    TrustLevel::unsigned(approval.kind)
                } else {
                    approval.trust
                };
                Some(ActivePayload {
                    kind: approval.kind,
                    hash: approval.hash,
                    grant: approval.grant.clone(),
                    trust,
                    source: None,
                })
            }
            _ => None,
        }
    }

    fn found(&self, id: &str) -> Option<&Discovered> {
        self.scan
            .plugins
            .iter()
            .find(|found| found.manifest.id == id)
    }

    pub(crate) const fn store(&self) -> &Store {
        &self.config.store
    }

    fn save(&self) -> Result<(), ManagerError> {
        if let Some(path) = &self.config.state_path {
            self.state.save(path)?;
        }
        Ok(())
    }

    fn known(&self, id: &str) -> Result<&PluginStatus, ManagerError> {
        self.status(id)
            .ok_or_else(|| ManagerError::Unknown(id.to_owned()))
    }

    /// Enables a plugin, or accepts a change waiting for review, exactly as
    /// `review` showed it: the payload is copied into the store and the
    /// approval saved. Nothing is executed.
    ///
    /// # Errors
    ///
    /// [`ManagerError::Stale`] when the plugin changed since the review,
    /// [`ManagerError::Blocked`] for a plugin with problems, or the store
    /// or state failure.
    pub fn enable(&mut self, review: &Review) -> Result<(), ManagerError> {
        let status = self.known(&review.id)?;
        let Some(plugin) = &status.plugin else {
            return Err(ManagerError::Builtin(review.id.clone()));
        };
        if !plugin.problems.is_empty() {
            return Err(ManagerError::Blocked {
                id: review.id.clone(),
                problems: plugin.problems.clone(),
            });
        }
        if plugin.hash != review.hash || plugin.requested != review.grant {
            return Err(ManagerError::Stale(review.id.clone()));
        }
        let found = self
            .found(&review.id)
            .expect("a plugin status comes from the scan");
        let approval = Approval {
            kind: plugin.kind,
            hash: plugin.hash,
            grant: plugin.requested.clone(),
            trust: status.trust,
            enabled: true,
        };
        self.config.store.admit(
            &found.payload_path(),
            approval.hash,
            approval.kind == PluginKind::Native,
        )?;
        let previous = self.state.approvals.insert(review.id.clone(), approval);
        if let Err(error) = self.save() {
            self.restore_approval(&review.id, previous);
            return Err(error);
        }
        self.refresh();
        Ok(())
    }

    fn restore_approval(&mut self, id: &str, previous: Option<Approval>) {
        match previous {
            Some(approval) => self.state.approvals.insert(id.to_owned(), approval),
            None => self.state.approvals.remove(id),
        };
    }

    /// Turns a provider off. A plugin keeps its approval, so turning the
    /// same payload back on needs no new review; a built-in is listed as
    /// disabled.
    ///
    /// # Errors
    ///
    /// [`ManagerError::Unknown`], or the state failure.
    pub fn disable(&mut self, id: &str) -> Result<(), ManagerError> {
        let status = self.known(id)?;
        if status.plugin.is_none() {
            return self.set_builtin(id, false);
        }
        let Some(approval) = self.state.approvals.get_mut(id) else {
            return Ok(());
        };
        let before = std::mem::replace(&mut approval.enabled, false);
        if let Err(error) = self.save() {
            self.state
                .approvals
                .get_mut(id)
                .expect("present above")
                .enabled = before;
            return Err(error);
        }
        self.refresh();
        Ok(())
    }

    /// Turns a built-in provider on or off.
    ///
    /// # Errors
    ///
    /// [`ManagerError::Unknown`] for an ID that is not built in, or the
    /// state failure.
    pub fn set_builtin(&mut self, id: &str, enabled: bool) -> Result<(), ManagerError> {
        if !self.is_builtin(id) {
            return Err(ManagerError::Unknown(id.to_owned()));
        }
        let changed = if enabled {
            self.state.disabled_builtins.remove(id)
        } else {
            self.state.disabled_builtins.insert(id.to_owned())
        };
        if changed && let Err(error) = self.save() {
            if enabled {
                self.state.disabled_builtins.insert(id.to_owned());
            } else {
                self.state.disabled_builtins.remove(id);
            }
            return Err(error);
        }
        self.refresh();
        Ok(())
    }

    /// Whether a built-in provider should be registered.
    #[must_use]
    pub fn builtin_enabled(&self, id: &str) -> bool {
        !self.state.disabled_builtins.contains(id)
    }

    /// Forgets the approval for `id`: the plugin is disabled and its next
    /// enable needs a full review.
    ///
    /// # Errors
    ///
    /// The state failure.
    pub fn forget(&mut self, id: &str) -> Result<(), ManagerError> {
        let Some(previous) = self.state.approvals.remove(id) else {
            return Ok(());
        };
        if let Err(error) = self.save() {
            self.state.approvals.insert(id.to_owned(), previous);
            return Err(error);
        }
        self.refresh();
        Ok(())
    }

    /// Removes stored payloads no approval names.
    ///
    /// # Errors
    ///
    /// The store failure.
    pub fn collect_garbage(&self) -> Result<usize, ManagerError> {
        let keep: Vec<_> = self
            .state
            .approvals
            .values()
            .map(|approval| approval.hash)
            .collect();
        Ok(self.config.store.retain(&keep)?)
    }

    /// Trusts a publisher's minisign key for plugin signatures.
    ///
    /// # Errors
    ///
    /// [`ManagerError::Trust`] for a malformed or duplicate key, or the
    /// state failure.
    pub fn pin_key(&mut self, name: &str, key: &str) -> Result<(), ManagerError> {
        self.trust.add(name, key, KeyOrigin::Pinned)?;
        let added = self.trust.keys().last().expect("just added").clone();
        self.state
            .pinned_keys
            .push((added.name.clone(), added.encoded.clone()));
        if let Err(error) = self.save() {
            self.state.pinned_keys.pop();
            self.trust.remove(&added.encoded)?;
            return Err(error);
        }
        self.refresh();
        Ok(())
    }

    /// Stops trusting a pinned key.
    ///
    /// # Errors
    ///
    /// [`ManagerError::Trust`] for a bundled or unknown key, or the state
    /// failure.
    pub fn unpin_key(&mut self, encoded: &str) -> Result<(), ManagerError> {
        let removed = self.trust.remove(encoded)?;
        let before = self.state.pinned_keys.clone();
        self.state.pinned_keys.retain(|(_, key)| key != encoded);
        if let Err(error) = self.save() {
            self.state.pinned_keys = before;
            self.trust
                .add(&removed.name, &removed.encoded, KeyOrigin::Pinned)?;
            return Err(error);
        }
        self.refresh();
        Ok(())
    }

    /// Every setting of `id`, stored values over defaults, and the stored
    /// values the schema refuses.
    #[must_use]
    pub fn settings(&self, id: &str) -> Option<Resolved> {
        let schema = &self.status(id)?.plugin.as_ref()?.settings;
        let empty = BTreeMap::new();
        Some(schema.resolve(self.state.settings.get(id).unwrap_or(&empty)))
    }

    /// Stores a setting value after checking it against the plugin's schema.
    ///
    /// # Errors
    ///
    /// [`ManagerError::Value`] for a value the schema refuses, or the state
    /// failure.
    pub fn set_setting(
        &mut self,
        id: &str,
        key: &str,
        value: SettingValue,
    ) -> Result<SettingValue, ManagerError> {
        let plugin = self
            .known(id)?
            .plugin
            .as_ref()
            .ok_or_else(|| ManagerError::Builtin(id.to_owned()))?;
        let value = plugin.settings.check(key, value)?;
        let before = self.state.settings.get(id).cloned();
        self.state
            .settings
            .entry(id.to_owned())
            .or_default()
            .insert(key.to_owned(), value.clone());
        self.commit_settings(id, before)?;
        Ok(value)
    }

    /// Returns a setting to its default.
    ///
    /// # Errors
    ///
    /// The state failure.
    pub fn reset_setting(&mut self, id: &str, key: &str) -> Result<(), ManagerError> {
        let before = self.state.settings.get(id).cloned();
        let Some(values) = self.state.settings.get_mut(id) else {
            return Ok(());
        };
        values.remove(key);
        if values.is_empty() {
            self.state.settings.remove(id);
        }
        self.commit_settings(id, before)
    }

    fn commit_settings(
        &mut self,
        id: &str,
        before: Option<BTreeMap<String, SettingValue>>,
    ) -> Result<(), ManagerError> {
        self.save().inspect_err(|_| match before {
            Some(values) => {
                self.state.settings.insert(id.to_owned(), values);
            }
            None => {
                self.state.settings.remove(id);
            }
        })
    }

    fn pin_target(&self, provider: Option<&str>) -> Result<(), ManagerError> {
        match provider {
            Some(id) if self.status(id).is_none() => Err(ManagerError::Unknown(id.to_owned())),
            _ => Ok(()),
        }
    }

    /// Opens files ending in `.extension` with `provider`, or clears the
    /// choice.
    ///
    /// # Errors
    ///
    /// [`ManagerError::Extension`], [`ManagerError::Unknown`], or the state
    /// failure.
    pub fn pin_extension(
        &mut self,
        extension: &str,
        provider: Option<&str>,
    ) -> Result<(), ManagerError> {
        let extension = extension.trim_start_matches('.').to_ascii_lowercase();
        if !valid_extension(&extension) {
            return Err(ManagerError::Extension(extension));
        }
        self.pin_target(provider)?;
        let pins = &mut self.state.open_with.extensions;
        let before = match provider {
            Some(id) => pins.insert(extension.clone(), id.to_owned()),
            None => pins.remove(&extension),
        };
        self.save().inspect_err(|_| {
            let pins = &mut self.state.open_with.extensions;
            match before {
                Some(id) => pins.insert(extension.clone(), id),
                None => pins.remove(&extension),
            };
        })
    }

    /// Opens the book `book` (the application's key for it) with
    /// `provider`, or clears the choice.
    ///
    /// # Errors
    ///
    /// [`ManagerError::BookKey`], [`ManagerError::Unknown`], or the state
    /// failure.
    pub fn pin_book(&mut self, book: &str, provider: Option<&str>) -> Result<(), ManagerError> {
        if book.is_empty() {
            return Err(ManagerError::BookKey);
        }
        self.pin_target(provider)?;
        let pins = &mut self.state.open_with.books;
        let before = match provider {
            Some(id) => pins.insert(book.to_owned(), id.to_owned()),
            None => pins.remove(book),
        };
        self.save().inspect_err(|_| {
            let pins = &mut self.state.open_with.books;
            match before {
                Some(id) => pins.insert(book.to_owned(), id),
                None => pins.remove(book),
            };
        })
    }

    /// The provider chosen for `.extension`, if any.
    #[must_use]
    pub fn extension_pin(&self, extension: &str) -> Option<&str> {
        self.state
            .open_with
            .extensions
            .get(&extension.trim_start_matches('.').to_ascii_lowercase())
            .map(String::as_str)
    }

    /// The provider chosen for `book`, if any.
    #[must_use]
    pub fn book_pin(&self, book: &str) -> Option<&str> {
        self.state.open_with.books.get(book).map(String::as_str)
    }

    /// Routes the user's choices through `registry`, replacing those it
    /// held: the extension pins, and `book`'s pin when the registry serves
    /// that book.
    pub fn apply_pins(&self, registry: &mut Registry, book: Option<&str>) {
        registry.set_pins(
            self.state
                .open_with
                .extensions
                .iter()
                .map(|(extension, id)| (extension.as_str(), id.as_str())),
        );
        registry.pin_book(book.and_then(|book| self.book_pin(book)));
    }

    /// The providers "Open with" offers for `.extension`: the active ones,
    /// those listing the extension first, then by name.
    #[must_use]
    pub fn open_with_choices(&self, extension: &str) -> Vec<OpenWithChoice> {
        let extension = extension.trim_start_matches('.').to_ascii_lowercase();
        let pinned = self.extension_pin(&extension);
        let mut choices: Vec<_> = self
            .statuses
            .iter()
            .filter(|status| status.is_active())
            .map(|status| OpenWithChoice {
                id: status.id.clone(),
                name: status.name.clone(),
                trust: status.trust,
                lists_extension: status.extensions.contains(&extension),
                pinned: pinned == Some(status.id.as_str()),
            })
            .collect();
        choices.sort_by(|left, right| {
            (!left.lists_extension, &left.name, &left.id).cmp(&(
                !right.lists_extension,
                &right.name,
                &right.id,
            ))
        });
        choices
    }

    /// Copies a plugin directory into the install root, replacing the copy
    /// of the same provider the root holds, after checking it as discovery
    /// would.
    /// Only the manifest, payload, license and signature are copied, and
    /// nothing is executed. An installed update waits for review like any
    /// other change.
    ///
    /// # Errors
    ///
    /// [`ManagerError::NoInstallRoot`], the directory's
    /// [`ManagerError::Discovery`] failure, or [`ManagerError::Install`].
    pub fn install(&mut self, from: &Path) -> Result<PathBuf, ManagerError> {
        self.install_checked(from, |_| Ok(()))
    }

    /// Installs a staged download of a plugin the index lists, after
    /// checking the copy about to be installed against the index entry.
    ///
    /// # Errors
    ///
    /// [`ManagerError::NoIndex`], [`ManagerError::NotInIndex`], or the
    /// install failure.
    pub fn install_from_index(&mut self, staged: &Path) -> Result<PathBuf, ManagerError> {
        let index = self.index.clone().ok_or(ManagerError::NoIndex)?;
        // The copy is checked, not the staging folder, which could change
        // between a check and the copy.
        self.install_checked(staged, move |copy| {
            let id = &copy.manifest.id;
            let entry = index
                .entry(id)
                .ok_or_else(|| ManagerError::NotInIndex(format!("the index does not list {id}")))?;
            if !entry.loads_here() {
                return Err(ManagerError::NotInIndex(format!(
                    "the index lists {id} for another Leafturn API"
                )));
            }
            entry.matches(copy).map_err(ManagerError::NotInIndex)
        })
    }

    /// Copies the plugin folder `from` beside its target, checks the copy as
    /// discovery would and with `check`, and swaps it in.
    fn install_checked(
        &mut self,
        from: &Path,
        check: impl FnOnce(&Discovered) -> Result<(), ManagerError>,
    ) -> Result<PathBuf, ManagerError> {
        let root = self
            .config
            .roots
            .install_root()
            .ok_or(ManagerError::NoInstallRoot)?
            .clone();
        let staged = inspect(from, root.kind)?;
        check_install_support(staged.manifest.kind)?;
        let id = staged.manifest.id.clone();
        // A fresh scan: a folder dropped in since the last one counts.
        let target = install_target(&scan(&self.config.roots), &root.path, &id)?;
        let partial = root
            .path
            .join(format!(".{id}.{}.installing", std::process::id()));
        let retired = root
            .path
            .join(format!(".{id}.{}.replaced", std::process::id()));
        // Left by an earlier process with this ID that stopped midway: a
        // copy it made, and a copy it replaced.
        clear_leftover(&partial)?;
        clear_leftover(&retired)?;
        let failed = |error: std::io::Error| ManagerError::Install(error.to_string());
        fs::create_dir_all(&root.path).map_err(failed)?;
        // A new folder, so a failed install removes only what it copied.
        fs::create_dir(&partial).map_err(failed)?;
        let installed = copy_plugin(&staged, &partial).and_then(|()| {
            let copied = inspect(&partial, root.kind)?;
            if copied.manifest.id != id {
                return Err(ManagerError::Install(format!(
                    "{} changed while it was copied",
                    from.display()
                )));
            }
            check_install_support(copied.manifest.kind)?;
            check(&copied)?;
            swap(&partial, &target, &retired)
        });
        if installed.is_err() {
            let _ = fs::remove_dir_all(&partial);
        }
        if matches!(installed, Ok(true)) {
            remove_package(&retired);
        }
        self.rescan();
        installed.map(|_| target)
    }

    /// The fetch policy.
    #[must_use]
    pub const fn fetch_policy(&self) -> FetchPolicy {
        self.state.fetch
    }

    /// Changes when the index is fetched.
    ///
    /// # Errors
    ///
    /// The state failure.
    pub fn set_fetch_policy(&mut self, policy: FetchPolicy) -> Result<(), ManagerError> {
        let before = std::mem::replace(&mut self.state.fetch, policy);
        self.save().inspect_err(|_| self.state.fetch = before)
    }

    /// Whether an unattended fetch is due at `now` under an opted-in
    /// interval.
    #[must_use]
    pub fn index_due(&self, now: SystemTime) -> bool {
        let last = self
            .state
            .last_fetch
            .map(|seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
        self.state.fetch.due(last, now)
    }

    /// Fetches the index from `source` and keeps it once its signature, by a
    /// bundled key, and its serial check out.
    ///
    /// # Errors
    ///
    /// [`ManagerError::Index`], or the state failure.
    pub fn refresh_index(
        &mut self,
        source: &dyn IndexSource,
        now: SystemTime,
    ) -> Result<&Index, ManagerError> {
        let (bytes, signature) = source.fetch().map_err(IndexError::Fetch)?;
        let index = verify_index(
            &bytes,
            &signature,
            &self.config.bundled_keys,
            self.state.last_serial,
        )?;
        let before = (self.state.last_serial, self.state.last_fetch);
        self.state.last_serial = Some(index.serial);
        self.state.last_fetch = Some(
            now.duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs()),
        );
        if let Err(error) = self.save() {
            (self.state.last_serial, self.state.last_fetch) = before;
            return Err(error);
        }
        Ok(self.index.insert(index))
    }

    /// The index fetched in this session.
    #[must_use]
    pub const fn index(&self) -> Option<&Index> {
        self.index.as_ref()
    }
}

/// Where `id` goes in the install root `root`: the folder it already has
/// there, whatever its name, so the root never holds it twice, or a new
/// folder named after it. A folder that holds anything besides its package
/// is never replaced, since replacing it would delete the rest.
fn install_target(scan: &Scan, root: &Path, id: &str) -> Result<PathBuf, ManagerError> {
    let in_root = |dir: &Path| dir.parent() == Some(root);
    if scan
        .conflicts
        .iter()
        .any(|conflict| conflict.id == id && conflict.dirs.iter().any(|dir| in_root(dir)))
    {
        return Err(ManagerError::Install(format!(
            "{} holds {id} twice; remove one copy first",
            root.display()
        )));
    }
    let installed = scan
        .plugins
        .iter()
        .map(|found| (found.manifest.id.as_str(), &found.dir))
        .chain(
            scan.shadowed
                .iter()
                .map(|shadowed| (shadowed.id.as_str(), &shadowed.dir)),
        )
        .find(|(found, dir)| *found == id && in_root(dir))
        .map(|(_, dir)| dir.clone());
    let target = match installed {
        Some(dir) => dir,
        None => {
            let target = root.join(id);
            // A copy discovery refuses (a stale pin, a missing license,
            // another API) is still this plugin's when its manifest names
            // the ID, so an install can repair it.
            let named = plugin_table(&target)
                .is_some_and(|plugin| plugin.get("id").and_then(toml::Value::as_str) == Some(id));
            if fs::symlink_metadata(&target).is_ok() && !named {
                return Err(ManagerError::Install(format!(
                    "{} is in the way and does not hold {id}; move it first",
                    target.display()
                )));
            }
            target
        }
    };
    // A link is replaced as a link; what it points to is never touched.
    if fs::symlink_metadata(&target).is_ok_and(|metadata| metadata.is_dir()) {
        let extra = extras(&target)?;
        if !extra.is_empty() {
            return Err(ManagerError::Install(format!(
                "{} holds more than the plugin ({}); move that elsewhere first",
                target.display(),
                extra.join(", ")
            )));
        }
    }
    Ok(target)
}

/// What the folder `dir` holds besides its package, by name and sorted. Only
/// a regular file can be a package file: a link, device, FIFO or folder is
/// never one, whatever its name, and a folder ends in `/`. An entry that
/// cannot be read is an error, never skipped.
fn extras(dir: &Path) -> Result<Vec<String>, ManagerError> {
    let failed = |error: std::io::Error| ManagerError::Install(error.to_string());
    let package = package_files(dir);
    let mut extra = Vec::new();
    for entry in fs::read_dir(dir).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let kind = entry.file_type().map_err(failed)?;
        let name = entry.file_name();
        if kind.is_dir() {
            extra.push(name.to_string_lossy().into_owned() + "/");
        } else if !kind.is_file() || !package.contains(&name) {
            extra.push(name.to_string_lossy().into_owned());
        }
    }
    extra.sort();
    Ok(extra)
}

/// The `[plugin]` table of the manifest in `dir`, read as plain TOML, so
/// that a copy discovery refuses still says whose it is.
fn plugin_table(dir: &Path) -> Option<toml::Table> {
    let bytes = read_optional(&dir.join(MANIFEST_FILE), MANIFEST_FILE, MAX_MANIFEST_BYTES)
        .ok()
        .flatten()?;
    let mut manifest: toml::Table = std::str::from_utf8(&bytes).ok()?.parse().ok()?;
    match manifest.remove("plugin")? {
        toml::Value::Table(plugin) => Some(plugin),
        _ => None,
    }
}

/// The files a plugin folder's package consists of: the manifest, license
/// and signature, and the payload its manifest names.
fn package_files(dir: &Path) -> Vec<std::ffi::OsString> {
    let mut files: Vec<std::ffi::OsString> = [MANIFEST_FILE, LICENSE_FILE, SIGNATURE_FILE]
        .into_iter()
        .map(Into::into)
        .collect();
    if let Some(payload) = plugin_table(dir)
        .and_then(|plugin| plugin.get("payload")?.as_str().map(str::to_owned))
        .filter(|payload| valid_payload_name(payload))
    {
        files.push(payload.into());
    }
    files
}

/// Removes a copy of a plugin that should hold only its package: the link
/// itself when it is a link, otherwise the package files and then the
/// folder. Anything else keeps the folder, a hidden one that discovery
/// skips.
fn remove_package(dir: &Path) {
    if fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_symlink()) {
        // A directory link or junction on Windows is removed as a directory.
        if fs::remove_file(dir).is_err() {
            let _ = fs::remove_dir(dir);
        }
        return;
    }
    for file in package_files(dir) {
        let _ = fs::remove_file(dir.join(file));
    }
    let _ = fs::remove_dir(dir);
}

/// Clears `path` of what an earlier install left there: a link, or a
/// folder that holds only a package. Anything else stays as it is, and the
/// install stops.
fn clear_leftover(path: &Path) -> Result<(), ManagerError> {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if metadata.is_symlink()
        || (metadata.is_dir() && extras(path).is_ok_and(|extra| extra.is_empty()))
    {
        remove_package(path);
    }
    if fs::symlink_metadata(path).is_ok() {
        return Err(ManagerError::Install(format!(
            "{} is in the way; move it first",
            path.display()
        )));
    }
    Ok(())
}

/// Puts `partial` at `target`. An existing `target` moves to `retired`
/// first, and back if the second rename fails. Returns whether a copy was
/// replaced.
fn swap(partial: &Path, target: &Path, retired: &Path) -> Result<bool, ManagerError> {
    let failed = |error: std::io::Error| ManagerError::Install(error.to_string());
    let replacing = fs::symlink_metadata(target).is_ok();
    if replacing {
        fs::rename(target, retired).map_err(failed)?;
    }
    fs::rename(partial, target).map_err(|error| {
        if replacing {
            let _ = fs::rename(retired, target);
        }
        failed(error)
    })?;
    Ok(replacing)
}

/// Copies a checked plugin's files into a new, empty directory.
fn can_run(kind: PluginKind, runnable: &[PluginKind]) -> bool {
    runnable.contains(&kind) && install_supported(kind)
}

fn install_supported(kind: PluginKind) -> bool {
    kind != PluginKind::Native || Loader::supports_native_plugins()
}

fn check_install_support(kind: PluginKind) -> Result<(), ManagerError> {
    if install_supported(kind) {
        Ok(())
    } else {
        Err(ManagerError::Install(Problem::NoExecutor(kind).describe()))
    }
}

fn copy_plugin(staged: &Discovered, into: &Path) -> Result<(), ManagerError> {
    let failed = |error: std::io::Error| ManagerError::Install(error.to_string());
    let payload = staged.manifest.payload.as_str();
    let files = [
        (MANIFEST_FILE, MAX_MANIFEST_BYTES),
        (LICENSE_FILE, MAX_LICENSE_BYTES),
        (payload, MAX_PAYLOAD_BYTES),
        (SIGNATURE_FILE, MAX_SIGNATURE_BYTES),
    ];
    // One handle on the staged folder, so the four files are all its own.
    let folder = open_folder(&staged.dir).map_err(failed)?;
    for (name, limit) in files {
        let Some((mut handle, _)) = open_regular_in(&folder, name, name, limit)? else {
            continue;
        };
        let mut file = fs::File::create(into.join(name)).map_err(failed)?;
        std::io::copy(&mut std::io::Read::take(&mut handle, limit), &mut file).map_err(failed)?;
        file.sync_all().map_err(failed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
