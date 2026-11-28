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
//! lazily on the first stored member, mode 0700, opaque names, opened and
//! unlinked through the directory's handle without following links, and
//! removed when the last owner drops. A nested book hands in its own spool and
//! ancestry budget, so these files are charged to
//! `NestedArchiveLimits::max_spool_bytes` beside the inner archives and cannot
//! exceed it.
//!
//! A file's bytes stay charged until it is unlinked *and* the last reader that
//! opened it has closed it: an unlinked file still occupies the disk while a
//! descriptor is open, so refunding earlier would let the quota be exceeded.

use std::{
    collections::HashMap,
    io::Read as _,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use lt_format_api::{AccessClass, Limit, ProviderError};
use lt_source::{AncestryBudget, Spool, SpoolFile};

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
        used_at: u64,
    },
}

/// One file the spool holds charged bytes for.
struct Held {
    file: SpoolFile,
    len: u64,
    /// Readers that have it open or are about to. A file with readers is not
    /// evicted.
    readers: u32,
    /// No longer in the index. Its bytes are refunded once it is unlinked and
    /// unread.
    retired: bool,
    unlinked: bool,
}

#[derive(Default)]
struct State {
    /// Reserved and held bytes. Never above the quota.
    used: u64,
    clock: u64,
    next_id: u64,
    entries: HashMap<Key, Slot>,
    held: HashMap<u64, Held>,
}

pub(super) struct SolidSpool {
    spool: Arc<Spool>,
    quota: u64,
    /// Present for a nested book: the ancestry budget that also meters its
    /// inner-archive spool, so both draw on `max_spool_bytes`.
    budget: Option<Arc<AncestryBudget>>,
    state: Mutex<State>,
}

/// Holds a reader count on one file for as long as it lives.
struct Reader<'a> {
    spool: &'a SolidSpool,
    id: u64,
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        let mut state = self.spool.lock();
        if let Some(held) = state.held.get_mut(&self.id) {
            held.readers -= 1;
        }
        self.spool.settle(&mut state, self.id);
    }
}

/// Bytes reserved for a member being written. Dropping it, including by
/// unwinding, releases the reservation unless the write left a file behind.
struct Reservation<'a> {
    spool: &'a SolidSpool,
    key: Key,
    len: u64,
    /// The file being written, named as soon as it exists. If the write fails
    /// or unwinds and the file could not be unlinked, it is still here: its
    /// bytes stay charged and the file is retried like any retired file.
    created: Option<SpoolFile>,
    committed: bool,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let mut state = self.spool.lock();
        state.entries.remove(&self.key);
        if let Some(file) = self.created.take() {
            state.next_id += 1;
            let id = state.next_id;
            state.held.insert(
                id,
                Held {
                    file,
                    len: self.len,
                    readers: 0,
                    retired: true,
                    unlinked: false,
                },
            );
        } else {
            state.used -= self.len;
            self.spool.refund(self.len);
        }
    }
}

impl SolidSpool {
    /// A spool of its own under `root`, or the OS temp directory.
    pub(super) fn standalone(quota: u64, root: Option<std::path::PathBuf>) -> Arc<Self> {
        Arc::new(Self::new(Spool::new(root), quota, None))
    }

    /// A spool sharing `spool` and `budget` with a nested book. Its bytes are
    /// charged to `budget`'s spool limit and refunded when released.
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

    pub(super) fn directory(&self) -> Option<std::path::PathBuf> {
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

    /// Retired files that could not be unlinked yet.
    #[cfg(test)]
    fn stuck_count(&self) -> usize {
        self.lock()
            .held
            .values()
            .filter(|held| held.retired && !held.unlinked)
            .count()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The spooled bytes of `key`, or `None` when they are absent or unusable.
    /// The caller reads the member from its session in that case.
    ///
    /// # Errors
    ///
    /// Returns [`Limit::OutputBytes`] when the member is larger than `cap`, the
    /// refusal the session gives the same read.
    pub(super) fn get(&self, key: Key, cap: u32) -> Result<Option<Vec<u8>>, ProviderError> {
        self.get_while_open(key, cap, || {})
    }

    /// [`Self::get`], running `open` once the file is open and counted.
    fn get_while_open(
        &self,
        key: Key,
        cap: u32,
        open: impl FnOnce(),
    ) -> Result<Option<Vec<u8>>, ProviderError> {
        if self.quota == 0 {
            return Ok(None);
        }
        let (id, file, len) = {
            let mut state = self.lock();
            state.clock += 1;
            let clock = state.clock;
            let Some(Slot::Ready { id, used_at }) = state.entries.get_mut(&key) else {
                return Ok(None);
            };
            *used_at = clock;
            let id = *id;
            let held = state.held.get_mut(&id).expect("a ready entry is held");
            held.readers += 1;
            (id, held.file.clone(), held.len)
        };
        let _reader = Reader { spool: self, id };
        if len > u64::from(cap) {
            return Err(ProviderError::LimitExceeded(Limit::OutputBytes));
        }
        let bytes = self.read_file(&file, len, open);
        if bytes.is_none() {
            self.discard(key, id);
        }
        Ok(bytes)
    }

    /// Reads a whole member. The descriptor is closed when this returns, so
    /// the caller's reader count outlives it.
    fn read_file(&self, file: &SpoolFile, len: u64, open: impl FnOnce()) -> Option<Vec<u8>> {
        let file = self.spool.open_file(file).ok()?;
        open();
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() != len {
            return None;
        }
        let mut bytes = Vec::with_capacity(usize::try_from(len).ok()?);
        file.take(len).read_to_end(&mut bytes).ok()?;
        (bytes.len() as u64 == len).then_some(bytes)
    }

    /// Keeps `bytes` for later reads of `key` when they fit the quota,
    /// evicting the least recently used members to make room. Any failure
    /// leaves the spool without the member.
    pub(super) fn store(&self, key: Key, bytes: &[u8]) {
        self.store_with(key, bytes, || {}, Spool::write_file);
    }

    /// [`Self::store`] with `between` run once the bytes are reserved and
    /// `write` standing in for the spool's write.
    fn store_with(
        &self,
        key: Key,
        bytes: &[u8],
        between: impl FnOnce(),
        write: impl FnOnce(&Spool, &[u8], &mut Option<SpoolFile>) -> std::io::Result<SpoolFile>,
    ) {
        let len = bytes.len() as u64;
        if self.quota == 0 || len == 0 || len > self.quota {
            return;
        }
        if !self.reserve(key, len) {
            return;
        }
        let mut reservation = Reservation {
            spool: self,
            key,
            len,
            created: None,
            committed: false,
        };
        between();
        // On failure the reservation releases or retains the file, whichever
        // it needs.
        if let Ok(file) = write(&self.spool, bytes, &mut reservation.created) {
            let mut state = self.lock();
            state.clock += 1;
            state.next_id += 1;
            let (id, used_at) = (state.next_id, state.clock);
            state.held.insert(
                id,
                Held {
                    file,
                    len,
                    readers: 0,
                    retired: false,
                    unlinked: false,
                },
            );
            state.entries.insert(key, Slot::Ready { id, used_at });
            reservation.committed = true;
        }
    }

    /// Reserves `len` bytes for `key`, evicting as needed. Nothing is evicted
    /// unless the members that can still be evicted would free every byte
    /// `len` needs, and a member whose file cannot be unlinked stays cached
    /// and readable.
    fn reserve(&self, key: Key, len: u64) -> bool {
        let mut state = self.lock();
        if state.entries.contains_key(&key) {
            return false;
        }
        self.retry_retired(&mut state);
        // Members whose unlink failed during this reservation.
        let mut kept = Vec::new();
        loop {
            if state
                .used
                .checked_add(len)
                .is_some_and(|total| total <= self.quota)
                && self.charge(len)
            {
                state.used += len;
                state.entries.insert(key, Slot::Pending);
                return true;
            }
            let candidates = Self::evictable(&state, &kept);
            let reclaimable: u64 = candidates
                .iter()
                .map(|&(_, _, id)| state.held[&id].len)
                .sum();
            let free = self.quota.saturating_sub(state.used);
            let budget_free = self
                .budget
                .as_ref()
                .map_or(u64::MAX, |budget| budget.remaining_spool_bytes());
            if free.saturating_add(reclaimable) < len
                || budget_free.saturating_add(reclaimable) < len
            {
                return false;
            }
            let Some(&(_, oldest, id)) = candidates.iter().min() else {
                return false;
            };
            if !self.evict(&mut state, oldest, id) {
                kept.push(id);
            }
        }
    }

    /// Cached members nobody is reading and no unlink has failed for, as
    /// (last use, key, file).
    fn evictable(state: &State, kept: &[u64]) -> Vec<(u64, Key, u64)> {
        state
            .entries
            .iter()
            .filter_map(|(key, slot)| match slot {
                Slot::Ready { id, used_at }
                    if state.held[id].readers == 0 && !kept.contains(id) =>
                {
                    Some((*used_at, *key, *id))
                }
                _ => None,
            })
            .collect()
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

    /// Drops a cached member, unlinking its file first. A file that cannot be
    /// unlinked is still on the disk and still readable, so the member stays
    /// cached with its bytes charged. Returns whether it was evicted.
    fn evict(&self, state: &mut State, key: Key, id: u64) -> bool {
        let held = state.held.get_mut(&id).expect("a ready entry is held");
        debug_assert_eq!(held.readers, 0);
        if self.spool.remove_file(&held.file).is_err() {
            return false;
        }
        held.unlinked = true;
        held.retired = true;
        state.entries.remove(&key);
        self.settle(state, id);
        true
    }

    fn retire(&self, state: &mut State, id: u64) {
        if let Some(held) = state.held.get_mut(&id) {
            held.retired = true;
        }
        self.settle(state, id);
    }

    /// Unlinks a retired file, and refunds its bytes once it is both unlinked
    /// and unread. A file that cannot be unlinked keeps its bytes charged, so
    /// the quota bounds the disk.
    fn settle(&self, state: &mut State, id: u64) {
        let Some(held) = state.held.get_mut(&id) else {
            return;
        };
        if !held.retired {
            return;
        }
        if !held.unlinked && self.spool.remove_file(&held.file).is_ok() {
            held.unlinked = true;
        }
        if held.unlinked && held.readers == 0 {
            let len = held.len;
            state.held.remove(&id);
            state.used -= len;
            self.refund(len);
        }
    }

    fn retry_retired(&self, state: &mut State) {
        let retired: Vec<u64> = state
            .held
            .iter()
            .filter(|(_, held)| held.retired)
            .map(|(id, _)| *id)
            .collect();
        for id in retired {
            self.settle(state, id);
        }
    }

    /// Retires a member whose file proved unusable, unless it was replaced.
    fn discard(&self, key: Key, id: u64) {
        let mut state = self.lock();
        let current =
            matches!(state.entries.get(&key), Some(Slot::Ready { id: now, .. }) if *now == id);
        if current {
            state.entries.remove(&key);
            self.retire(&mut state, id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_core::archive_budget::{BudgetLimit, NestedArchiveLimits};
    use std::{fs, path::Path};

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
        // 7 more bytes cannot fit even with the cached page evicted (4 + 7 is
        // over 10), so the page stays cached and nothing is evicted for it.
        spool.store((0, 3), &[0; 7]);
        assert!(spool.get((0, 3), 100).unwrap().is_none());
        assert!(spool.get((0, 2), 100).unwrap().is_some());
        assert_eq!(budget.usage().spool_bytes, 8);
        assert!(budget.usage().spool_bytes <= 10);
        assert!(matches!(
            budget.charge_spool(7),
            Err(BudgetLimit::SpoolBytes { .. })
        ));
    }

    #[test]
    fn a_member_that_cannot_fit_after_full_eviction_evicts_nothing() {
        let root = tempfile::tempdir().unwrap();
        let spool = spool(10, root.path());
        spool.store((0, 1), b"aaaa");
        spool.store((0, 2), b"bbbb");
        // Member 1 is being read, so only member 2 can be reclaimed: 2 free
        // plus 4 is short of 7.
        let (reached, release) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                spool
                    .get_while_open((0, 1), 100, || {
                        reached.wait();
                        release.wait();
                    })
                    .unwrap()
            });
            reached.wait();
            spool.store((0, 3), &[0; 7]);
            // Release before asserting, so a failure cannot leave the reader
            // waiting for ever.
            release.wait();
            assert!(reader.join().unwrap().is_some());
        });
        assert!(spool.get((0, 3), 100).unwrap().is_none());
        assert!(spool.get((0, 2), 100).unwrap().is_some());
        assert_eq!(spool.used_bytes(), 8);
    }

    #[test]
    fn a_retired_file_stays_charged_until_its_last_reader_closes_it() {
        let root = tempfile::tempdir().unwrap();
        let budget = Arc::new(AncestryBudget::new(NestedArchiveLimits {
            max_spool_bytes: 8,
            ..NestedArchiveLimits::DEFAULT
        }));
        let shared = Spool::new(Some(root.path().to_path_buf()));
        let spool = SolidSpool::nested(shared, Arc::clone(&budget), 8);
        spool.store((0, 1), b"aaaaaaaa");
        let id = match spool.lock().entries[&(0, 1)] {
            Slot::Ready { id, .. } => id,
            Slot::Pending => unreachable!(),
        };
        let (reached, release) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                spool
                    .get_while_open((0, 1), 100, || {
                        reached.wait();
                        release.wait();
                    })
                    .unwrap()
            });
            reached.wait();
            // Another reader found the file unusable and retired it.
            spool.discard((0, 1), id);
            let held = (
                on_disk(&spool),
                spool.used_bytes(),
                budget.usage().spool_bytes,
            );
            spool.store((0, 2), b"bbbbbbbb");
            let stored = spool.get((0, 2), 100).unwrap();
            let still_held = spool.used_bytes();
            // Release before asserting, so a failure cannot leave the reader
            // waiting for ever.
            release.wait();
            let read = reader.join().unwrap();
            assert_eq!(
                held,
                (0, 8, 8),
                "unlinked, but the open descriptor holds it"
            );
            assert!(stored.is_none());
            assert_eq!(still_held, 8);
            assert!(read.is_some());
        });
        assert_eq!(spool.used_bytes(), 0);
        assert_eq!(budget.usage().spool_bytes, 0);
        spool.store((0, 2), b"bbbbbbbb");
        assert!(spool.get((0, 2), 100).unwrap().is_some());
    }

    #[test]
    fn a_panic_after_the_reservation_releases_it() {
        let root = tempfile::tempdir().unwrap();
        let budget = Arc::new(AncestryBudget::new(NestedArchiveLimits::DEFAULT));
        let shared = Spool::new(Some(root.path().to_path_buf()));
        let spool = SolidSpool::nested(shared, Arc::clone(&budget), 100);
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            spool.store_with((0, 1), b"abcd", || panic!("between"), Spool::write_file);
        }));
        assert!(unwound.is_err());
        assert_eq!(spool.used_bytes(), 0);
        assert_eq!(budget.usage().spool_bytes, 0);
        assert!(spool.lock().entries.is_empty());
        // The key is free again.
        spool.store((0, 1), b"abcd");
        assert!(spool.get((0, 1), 100).unwrap().is_some());
    }

    /// A write that leaves its file behind, as one whose unlink failed does.
    fn leaves_file(
        spool: &Spool,
        bytes: &[u8],
        created: &mut Option<SpoolFile>,
    ) -> std::io::Result<SpoolFile> {
        *created = Some(spool.write_file(bytes, &mut None)?);
        Err(std::io::Error::other("disk full"))
    }

    #[test]
    fn a_failed_write_that_leaves_a_file_keeps_its_bytes_charged() {
        let root = tempfile::tempdir().unwrap();
        let budget = Arc::new(AncestryBudget::new(NestedArchiveLimits::DEFAULT));
        let shared = Spool::new(Some(root.path().to_path_buf()));
        let spool = SolidSpool::nested(Arc::clone(&shared), Arc::clone(&budget), 100);
        spool.store_with((0, 1), b"abcd", || {}, leaves_file);
        assert_eq!(spool.used_bytes(), 4);
        assert_eq!(budget.usage().spool_bytes, 4);
        assert_eq!(spool.stuck_count(), 1);
        assert!(spool.get((0, 1), 100).unwrap().is_none());
        assert_eq!(on_disk(&spool), 4);
        // The next reservation retries the unlink, which now succeeds.
        spool.store((0, 2), b"efgh");
        assert_eq!(spool.stuck_count(), 0);
        assert_eq!(spool.used_bytes(), 4);
        assert_eq!(budget.usage().spool_bytes, 4);
        assert_eq!(on_disk(&spool), 4);
    }

    #[test]
    fn a_panic_during_the_write_that_leaves_a_file_keeps_its_bytes_charged() {
        let root = tempfile::tempdir().unwrap();
        let budget = Arc::new(AncestryBudget::new(NestedArchiveLimits::DEFAULT));
        let shared = Spool::new(Some(root.path().to_path_buf()));
        let spool = SolidSpool::nested(Arc::clone(&shared), Arc::clone(&budget), 100);
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            spool.store_with(
                (0, 1),
                b"abcd",
                || {},
                |spool, bytes, created| {
                    let _ = leaves_file(spool, bytes, created);
                    panic!("write panics");
                },
            );
        }));
        assert!(unwound.is_err());
        assert_eq!(spool.used_bytes(), 4, "the file is still on the disk");
        assert_eq!(budget.usage().spool_bytes, 4);
        assert_eq!(spool.stuck_count(), 1);
        assert!(spool.lock().entries.is_empty());
        assert_eq!(on_disk(&spool), 4);
        // The retry frees it.
        spool.store((0, 2), b"efgh");
        assert_eq!(spool.stuck_count(), 0);
        assert_eq!(budget.usage().spool_bytes, 4);
    }

    #[test]
    fn a_failed_write_without_a_leftover_refunds_everything() {
        let root = tempfile::tempdir().unwrap();
        let spool = spool(100, root.path());
        spool.store_with(
            (0, 1),
            b"abcd",
            || {},
            |_, _, _| Err(std::io::Error::other("disk full")),
        );
        assert_eq!(spool.used_bytes(), 0);
        assert_eq!(spool.stuck_count(), 0);
        assert!(spool.lock().entries.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn an_entry_replaced_by_a_symlink_is_dropped_and_never_followed() {
        let root = tempfile::tempdir().unwrap();
        let spool = spool(100, root.path());
        spool.store((0, 1), b"abcd");
        spool.store((0, 2), b"wxyz");
        let dir = spool.directory().unwrap();
        // Names sort in write order.
        let mut names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        fs::remove_file(dir.join(&names[0])).unwrap();
        // Same length, inside the directory, so only the link check stops it.
        std::os::unix::fs::symlink(&names[1], dir.join(&names[0])).unwrap();
        assert_eq!(spool.get((0, 1), 100).unwrap(), None);
        assert_eq!(spool.used_bytes(), 4);
        assert_eq!(
            spool.get((0, 2), 100).unwrap().as_deref(),
            Some(&b"wxyz"[..])
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_eviction_unlink_keeps_the_readable_members_cached() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().unwrap();
        let spool = spool(8, root.path());
        spool.store((0, 1), b"aaaa");
        spool.store((0, 2), b"bbbb");
        let dir = spool.directory().unwrap();
        let lock = |mode| fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
        lock(0o500);
        let bound = fs::File::create(dir.join("probe")).is_err();
        if !bound {
            let _ = fs::remove_file(dir.join("probe"));
            lock(0o700);
            return;
        }
        // Neither member can be unlinked, so neither makes room.
        spool.store((0, 3), b"cccc");
        let kept = (
            spool.get((0, 1), 100).unwrap(),
            spool.get((0, 2), 100).unwrap(),
            spool.get((0, 3), 100).unwrap(),
        );
        let used = spool.used_bytes();
        lock(0o700);
        assert_eq!(kept.0.as_deref(), Some(&b"aaaa"[..]));
        assert_eq!(kept.1.as_deref(), Some(&b"bbbb"[..]));
        assert_eq!(kept.2, None);
        assert_eq!(used, 8);
        assert_eq!(spool.stuck_count(), 0);
        // Once unlinking works again the oldest goes, as usual.
        spool.store((0, 3), b"cccc");
        assert!(spool.get((0, 3), 100).unwrap().is_some());
        assert!(spool.get((0, 1), 100).unwrap().is_none());
        assert_eq!(spool.used_bytes(), 8);
    }
}
