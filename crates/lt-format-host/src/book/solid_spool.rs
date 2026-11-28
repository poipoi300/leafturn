//! A bounded, quota-charged on-disk cache of decoded solid and forward-only
//! archive members.
//!
//! A solid or forward-only archive cannot reach an earlier member without
//! decompressing again from its restart point. NeeView's `PreExtractSolidSize`
//! answers with a spool of extracted members; this is the same policy under a
//! strict byte quota with least-recently-used eviction.
//!
//! The spool is an accelerator. Every failure of the spool itself (a full disk,
//! a vanished file, an unlink that fails) leaves the read to the provider
//! session, so a member the worker already decoded is never lost to it.
//!
//! Files live in a private directory owned by [`lt_source::Spool`]: created
//! lazily on the first stored member, mode 0700, opaque names, removed when the
//! last owner drops. A nested book hands in its own spool and ancestry budget,
//! so these files are charged to `NestedArchiveLimits::max_spool_bytes` beside
//! the inner archives and cannot exceed it.

use std::{
    collections::HashMap,
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use lt_format_api::{AccessClass, Limit, ProviderError};
use lt_source::{AncestryBudget, Spool};

/// Default quota, NeeView's `PreExtractSolidSize` (1000 MiB).
pub const DEFAULT_SOLID_SPOOL_BYTES: u64 = 1000 << 20;

/// Whether members of this access class are worth spooling.
pub(super) const fn spoolable(access: AccessClass) -> bool {
    matches!(access, AccessClass::SolidGroup | AccessClass::Forward)
}

/// Container index and provider token. A direct archive is container 0.
pub(super) type Key = (usize, u64);

enum Slot {
    /// Bytes reserved against the quota while the file is being written. It
    /// is never evicted and never read.
    Pending,
    Ready {
        id: u64,
        path: PathBuf,
        len: u64,
        used_at: u64,
    },
}

#[derive(Default)]
struct State {
    /// Reserved, written and stuck bytes. Never above the quota.
    used: u64,
    clock: u64,
    next_id: u64,
    entries: HashMap<Key, Slot>,
    /// Files whose unlink failed. They keep their bytes charged until a later
    /// attempt, or the spool's drop, removes them.
    stuck: Vec<(PathBuf, u64)>,
}

pub(super) struct SolidSpool {
    spool: Arc<Spool>,
    quota: u64,
    /// Present for a nested book: the ancestry budget that also meters its
    /// inner-archive spool, so both draw on `max_spool_bytes`.
    budget: Option<Arc<AncestryBudget>>,
    state: Mutex<State>,
}

impl SolidSpool {
    /// A spool of its own under `root`, or the OS temp directory.
    pub(super) fn standalone(quota: u64, root: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self::new(Spool::new(root), quota, None))
    }

    /// A spool sharing `spool` and `budget` with a nested book. Its bytes are
    /// charged to `budget`'s spool limit and refunded when evicted.
    pub(super) fn nested(spool: Arc<Spool>, budget: Arc<AncestryBudget>, quota: u64) -> Arc<Self> {
        Arc::new(Self::new(spool, quota, Some(budget)))
    }

    fn new(spool: Arc<Spool>, quota: u64, budget: Option<Arc<AncestryBudget>>) -> Self {
        Self {
            spool,
            quota,
            budget,
            state: Mutex::new(State::default()),
        }
    }

    pub(super) fn directory(&self) -> Option<PathBuf> {
        self.spool.directory()
    }

    pub(super) fn file_count(&self) -> usize {
        self.spool.file_count()
    }

    /// Bytes currently charged to the quota.
    #[cfg(test)]
    pub(super) fn used_bytes(&self) -> u64 {
        self.lock().used
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The spooled bytes of `key`, or `None` when they are absent or unusable.
    /// The caller reads the member from its session in that case.
    ///
    /// # Errors
    ///
    /// Returns [`Limit::OutputBytes`] when the member is larger than `cap`, the
    /// refusal the session gives the same read.
    pub(super) fn get(&self, key: Key, cap: u32) -> Result<Option<Vec<u8>>, ProviderError> {
        if self.quota == 0 {
            return Ok(None);
        }
        let (id, path, len) = {
            let mut state = self.lock();
            state.clock += 1;
            let clock = state.clock;
            match state.entries.get_mut(&key) {
                Some(Slot::Ready {
                    id,
                    path,
                    len,
                    used_at,
                }) => {
                    *used_at = clock;
                    (*id, path.clone(), *len)
                }
                _ => return Ok(None),
            }
        };
        if len > u64::from(cap) {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        if let Some(bytes) = read_exact_file(&path, len) {
            return Ok(Some(bytes));
        }
        self.discard(key, id);
        Ok(None)
    }

    /// Keeps `bytes` for later reads of `key` when they fit the quota,
    /// evicting the least recently used members to make room. Any failure
    /// leaves the spool without the member.
    pub(super) fn store(&self, key: Key, bytes: &[u8]) {
        let len = bytes.len() as u64;
        if self.quota == 0 || len == 0 || len > self.quota {
            return;
        }
        if !self.reserve(key, len) {
            return;
        }
        let written = self.spool.write_file(bytes);
        let mut state = self.lock();
        match written {
            Ok(path) => {
                state.clock += 1;
                state.next_id += 1;
                let slot = Slot::Ready {
                    id: state.next_id,
                    path,
                    len,
                    used_at: state.clock,
                };
                state.entries.insert(key, slot);
            }
            Err(_) => {
                state.entries.remove(&key);
                state.used -= len;
                drop(state);
                self.refund(len);
            }
        }
    }

    /// Reserves `len` bytes for `key`, evicting as needed.
    fn reserve(&self, key: Key, len: u64) -> bool {
        let mut state = self.lock();
        if state.entries.contains_key(&key) {
            return false;
        }
        self.retry_stuck(&mut state);
        loop {
            if state.used + len <= self.quota && self.charge(len) {
                state.used += len;
                state.entries.insert(key, Slot::Pending);
                return true;
            }
            if !self.evict_oldest(&mut state) {
                return false;
            }
        }
    }

    fn charge(&self, len: u64) -> bool {
        self.budget
            .as_ref()
            .is_none_or(|budget| budget.charge_spool(len).is_ok())
    }

    fn refund(&self, len: u64) {
        if let Some(budget) = &self.budget {
            budget.release_spool(len);
        }
    }

    /// Unlinks the least recently used written member. Returns whether there
    /// was one.
    fn evict_oldest(&self, state: &mut State) -> bool {
        let oldest = state
            .entries
            .iter()
            .filter_map(|(key, slot)| match slot {
                Slot::Ready { used_at, .. } => Some((*used_at, *key)),
                Slot::Pending => None,
            })
            .min()
            .map(|(_, key)| key);
        let Some(key) = oldest else {
            return false;
        };
        if let Some(Slot::Ready { path, len, .. }) = state.entries.remove(&key) {
            self.release(state, path, len);
        }
        true
    }

    /// Frees `len` bytes once `path` is unlinked. A file that cannot be
    /// unlinked keeps its bytes charged, so the quota bounds the disk.
    fn release(&self, state: &mut State, path: PathBuf, len: u64) {
        if self.spool.remove_file(&path).is_ok() {
            state.used -= len;
            self.refund(len);
        } else {
            state.stuck.push((path, len));
        }
    }

    fn retry_stuck(&self, state: &mut State) {
        for (path, len) in std::mem::take(&mut state.stuck) {
            self.release(state, path, len);
        }
    }

    /// Drops a member whose file proved unusable, unless it was replaced.
    fn discard(&self, key: Key, id: u64) {
        let mut state = self.lock();
        let current =
            matches!(state.entries.get(&key), Some(Slot::Ready { id: now, .. }) if *now == id);
        if !current {
            return;
        }
        if let Some(Slot::Ready { path, len, .. }) = state.entries.remove(&key) {
            self.release(&mut state, path, len);
        }
    }
}

fn read_exact_file(path: &Path, len: u64) -> Option<Vec<u8>> {
    let file = fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() != len {
        return None;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).ok()?);
    file.take(len).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 == len).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_core::archive_budget::{BudgetLimit, NestedArchiveLimits};

    fn spool(quota: u64, root: &Path) -> Arc<SolidSpool> {
        SolidSpool::standalone(quota, Some(root.to_path_buf()))
    }

    fn on_disk(spool: &SolidSpool) -> u64 {
        spool.directory().map_or(0, |dir| {
            // A member may be unlinked between the listing and its length.
            fs::read_dir(dir)
                .unwrap()
                .filter_map(|entry| entry.unwrap().metadata().ok())
                .map(|meta| meta.len())
                .sum()
        })
    }

    #[test]
    fn spoolable_classes_are_solid_and_forward() {
        assert!(spoolable(AccessClass::SolidGroup));
        assert!(spoolable(AccessClass::Forward));
        assert!(!spoolable(AccessClass::Random));
    }

    #[test]
    fn a_stored_member_reads_back_and_nothing_exists_before_it() {
        let root = tempfile::tempdir().unwrap();
        let spool = spool(100, root.path());
        assert!(spool.directory().is_none());
        assert_eq!(spool.get((0, 1), 100).unwrap(), None);
        assert!(spool.directory().is_none());
        spool.store((0, 1), b"abc");
        assert_eq!(
            spool.get((0, 1), 100).unwrap().as_deref(),
            Some(&b"abc"[..])
        );
        assert_eq!(spool.used_bytes(), 3);
        assert_eq!(spool.file_count(), 1);
    }

    #[test]
    fn eviction_drops_the_least_recently_used_member_and_unlinks_it() {
        let root = tempfile::tempdir().unwrap();
        let spool = spool(10, root.path());
        spool.store((0, 1), b"aaaa");
        spool.store((0, 2), b"bbbb");
        // Touching 1 makes 2 the oldest.
        assert!(spool.get((0, 1), 10).unwrap().is_some());
        spool.store((0, 3), b"cccc");
        assert!(spool.get((0, 2), 10).unwrap().is_none());
        assert!(spool.get((0, 1), 10).unwrap().is_some());
        assert!(spool.get((0, 3), 10).unwrap().is_some());
        assert_eq!(spool.used_bytes(), 8);
        assert_eq!(on_disk(&spool), 8);
        assert_eq!(spool.file_count(), 2);
    }

    #[test]
    fn a_member_over_the_quota_or_empty_is_not_stored() {
        let root = tempfile::tempdir().unwrap();
        let spool = spool(4, root.path());
        spool.store((0, 1), b"12345");
        spool.store((0, 2), b"");
        assert!(spool.directory().is_none());
        assert_eq!(spool.used_bytes(), 0);
        spool.store((0, 3), b"1234");
        assert!(spool.get((0, 3), 4).unwrap().is_some());
        // A member exactly the quota replaces everything older.
        spool.store((0, 4), b"wxyz");
        assert!(spool.get((0, 3), 4).unwrap().is_none());
        assert_eq!(spool.used_bytes(), 4);
    }

    #[test]
    fn a_zero_quota_never_creates_anything() {
        let root = tempfile::tempdir().unwrap();
        let spool = spool(0, root.path());
        spool.store((0, 1), b"x");
        assert_eq!(spool.get((0, 1), 10).unwrap(), None);
        assert!(spool.directory().is_none());
    }

    #[test]
    fn a_hit_above_the_cap_is_refused_like_the_session_would() {
        let root = tempfile::tempdir().unwrap();
        let spool = spool(100, root.path());
        spool.store((0, 1), b"abcd");
        assert!(matches!(
            spool.get((0, 1), 3),
            Err(ProviderError::LimitExceeded(Limit::OutputBytes))
        ));
        assert!(spool.get((0, 1), 4).unwrap().is_some());
    }

    #[test]
    fn a_missing_or_resized_file_is_evicted_and_refunded() {
        let root = tempfile::tempdir().unwrap();
        let spool = spool(100, root.path());
        spool.store((0, 1), b"abcd");
        spool.store((0, 2), b"efgh");
        let dir = spool.directory().unwrap();
        let mut files: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        files.sort();
        for (file, shrink) in files.iter().zip([false, true]) {
            if shrink {
                fs::write(file, b"x").unwrap();
            } else {
                fs::remove_file(file).unwrap();
            }
        }
        assert_eq!(spool.get((0, 1), 100).unwrap(), None);
        assert_eq!(spool.get((0, 2), 100).unwrap(), None);
        assert_eq!(spool.used_bytes(), 0);
        assert_eq!(spool.file_count(), 0);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        // The slot is free again.
        spool.store((0, 1), b"abcd");
        assert!(spool.get((0, 1), 100).unwrap().is_some());
    }

    #[test]
    fn a_failed_write_releases_its_reservation() {
        let root = tempfile::tempdir().unwrap();
        let blocker = root.path().join("file");
        fs::write(&blocker, b"x").unwrap();
        let spool = SolidSpool::standalone(100, Some(blocker.join("below")));
        spool.store((0, 1), b"abcd");
        assert_eq!(spool.used_bytes(), 0);
        assert_eq!(spool.get((0, 1), 100).unwrap(), None);
    }

    #[test]
    fn a_stored_key_is_not_stored_twice() {
        let root = tempfile::tempdir().unwrap();
        let spool = spool(100, root.path());
        spool.store((0, 1), b"abcd");
        spool.store((0, 1), b"abcd");
        assert_eq!(spool.used_bytes(), 4);
        assert_eq!(spool.file_count(), 1);
    }

    #[test]
    fn concurrent_stores_never_exceed_the_quota() {
        let root = tempfile::tempdir().unwrap();
        let spool = spool(40, root.path());
        std::thread::scope(|scope| {
            for worker in 0..8_u64 {
                let spool = &spool;
                scope.spawn(move || {
                    for round in 0..40_u64 {
                        let key = (0, worker * 100 + round);
                        spool.store(key, &[7; 10]);
                        assert!(spool.used_bytes() <= 40);
                        assert!(on_disk(spool) <= 40);
                        let _ = spool.get(key, 100);
                    }
                });
            }
        });
        assert!(spool.used_bytes() <= 40);
        assert!(on_disk(&spool) <= 40);
        assert_eq!(spool.used_bytes(), on_disk(&spool));
    }

    #[test]
    fn a_nested_spool_is_charged_to_the_ancestry_spool_limit() {
        let root = tempfile::tempdir().unwrap();
        let budget = Arc::new(AncestryBudget::new(NestedArchiveLimits {
            max_spool_bytes: 10,
            ..NestedArchiveLimits::DEFAULT
        }));
        let shared = Spool::new(Some(root.path().to_path_buf()));
        let spool = SolidSpool::nested(Arc::clone(&shared), Arc::clone(&budget), 1000);
        // An inner archive already spooled 4 bytes.
        budget.charge_spool(4).unwrap();
        spool.store((0, 1), b"aaaa");
        assert_eq!(budget.usage().spool_bytes, 8);
        // 4 more would pass 10, so the oldest member goes first.
        spool.store((0, 2), b"bbbb");
        assert_eq!(budget.usage().spool_bytes, 8);
        assert!(spool.get((0, 1), 100).unwrap().is_none());
        assert!(spool.get((0, 2), 100).unwrap().is_some());
        // A member the limit can never hold is skipped, not an error.
        spool.store((0, 3), &[0; 7]);
        assert!(spool.get((0, 3), 100).unwrap().is_none());
        assert!(budget.usage().spool_bytes <= 10);
        assert!(matches!(
            budget.charge_spool(7),
            Err(BudgetLimit::SpoolBytes { .. })
        ));
    }
}
