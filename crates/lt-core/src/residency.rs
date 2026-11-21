//! Byte-budgeted residency and per-frame upload admission.

use std::collections::HashMap;
use std::hash::Hash;

/// After crossing the budget, reclaim down to this share of it (PLAN §4.4).
const RECLAIM_PERCENT: u64 = 85;

/// Tracks which keys hold resident bytes and which were used this frame.
///
/// Eviction is least-recently-used by frame, never touches a key used in the
/// current frame, and breaks ties by key order so it is deterministic.
#[derive(Clone, Debug)]
pub struct Residency<K> {
    entries: HashMap<K, Entry>,
    used_bytes: u64,
    budget_bytes: u64,
    frame: u64,
}

#[derive(Clone, Copy, Debug)]
struct Entry {
    bytes: u64,
    last_frame: u64,
}

impl<K: Copy + Eq + Hash + Ord> Residency<K> {
    /// Creates an empty set with a byte budget.
    #[must_use]
    pub fn new(budget_bytes: u64) -> Self {
        Self {
            entries: HashMap::new(),
            used_bytes: 0,
            budget_bytes,
            frame: 0,
        }
    }

    /// The byte budget.
    #[must_use]
    pub const fn budget_bytes(&self) -> u64 {
        self.budget_bytes
    }

    /// Changes the byte budget. A smaller one takes effect at the next
    /// [`Self::reclaim`].
    pub const fn set_budget_bytes(&mut self, budget_bytes: u64) {
        self.budget_bytes = budget_bytes;
    }

    /// Bytes currently resident.
    #[must_use]
    pub const fn used_bytes(&self) -> u64 {
        self.used_bytes
    }

    /// Number of resident keys.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is resident.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether `key` is resident.
    #[must_use]
    pub fn contains(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    /// Starts a new frame; keys used from now on are protected from eviction
    /// until the next call.
    pub fn begin_frame(&mut self) {
        self.frame += 1;
    }

    /// Records `key` as resident with `bytes`, used in the current frame.
    ///
    /// # Panics
    ///
    /// Panics when `key` is already resident: a second insert would hide a
    /// double upload.
    pub fn insert(&mut self, key: K, bytes: u64) {
        let previous = self.entries.insert(
            key,
            Entry {
                bytes,
                last_frame: self.frame,
            },
        );
        assert!(previous.is_none(), "key inserted twice");
        self.used_bytes += bytes;
    }

    /// Marks a resident key as used in the current frame. Returns whether it
    /// was resident.
    pub fn touch(&mut self, key: &K) -> bool {
        match self.entries.get_mut(key) {
            Some(entry) => {
                entry.last_frame = self.frame;
                true
            }
            None => false,
        }
    }

    /// Forgets a key and returns its bytes.
    pub fn remove(&mut self, key: &K) -> Option<u64> {
        let entry = self.entries.remove(key)?;
        self.used_bytes -= entry.bytes;
        Some(entry.bytes)
    }

    /// Once usage exceeds the budget, evicts keys not used this frame,
    /// oldest first, until usage is at most 85% of the budget or only
    /// current-frame keys remain. Returns the evicted keys in eviction order.
    pub fn reclaim(&mut self) -> Vec<K> {
        if self.used_bytes <= self.budget_bytes {
            return Vec::new();
        }
        let target =
            u64::try_from(u128::from(self.budget_bytes) * u128::from(RECLAIM_PERCENT) / 100)
                .expect("a share of a u64 fits in u64");
        let mut candidates: Vec<(u64, K)> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.last_frame < self.frame)
            .map(|(&key, entry)| (entry.last_frame, key))
            .collect();
        candidates.sort_unstable();
        let mut evicted = Vec::new();
        for (_, key) in candidates {
            if self.used_bytes <= target {
                break;
            }
            self.remove(&key);
            evicted.push(key);
        }
        evicted
    }
}

/// Caps the bytes newly uploaded to the GPU in one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadMeter {
    limit_bytes: u64,
    spent_bytes: u64,
    admitted: u32,
    deferred: u32,
}

impl UploadMeter {
    /// Creates a meter allowing `limit_bytes` per frame.
    #[must_use]
    pub const fn new(limit_bytes: u64) -> Self {
        Self {
            limit_bytes,
            spent_bytes: 0,
            admitted: 0,
            deferred: 0,
        }
    }

    /// Changes the bytes allowed per frame, from the next frame on.
    pub const fn set_limit_bytes(&mut self, limit_bytes: u64) {
        self.limit_bytes = limit_bytes;
    }

    /// The bytes allowed per frame.
    #[must_use]
    pub const fn limit_bytes(&self) -> u64 {
        self.limit_bytes
    }

    /// Resets the per-frame counters.
    pub fn begin_frame(&mut self) {
        self.spent_bytes = 0;
        self.admitted = 0;
        self.deferred = 0;
    }

    /// Admits an upload when it fits the remaining allowance. The first
    /// upload of a frame is always admitted, so a sprite larger than the cap
    /// still makes progress.
    pub fn admit(&mut self, bytes: u64) -> bool {
        if self.admitted > 0 && self.spent_bytes + bytes > self.limit_bytes {
            self.deferred += 1;
            return false;
        }
        self.spent_bytes += bytes;
        self.admitted += 1;
        true
    }

    /// Bytes admitted this frame.
    #[must_use]
    pub const fn spent_bytes(&self) -> u64 {
        self.spent_bytes
    }

    /// Uploads admitted this frame.
    #[must_use]
    pub const fn admitted(&self) -> u32 {
        self.admitted
    }

    /// Uploads refused this frame.
    #[must_use]
    pub const fn deferred(&self) -> u32 {
        self.deferred
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reclaim_evicts_oldest_first_down_to_the_low_watermark() {
        let mut set = Residency::new(1000);
        for key in 0..10u32 {
            set.begin_frame();
            set.insert(key, 100);
        }
        set.begin_frame();
        set.insert(10, 100);
        assert_eq!(set.used_bytes(), 1100);
        assert_eq!(set.reclaim(), [0, 1, 2]);
        assert_eq!(set.used_bytes(), 800);
        assert!(set.reclaim().is_empty());
    }

    #[test]
    fn small_budgets_reclaim_to_their_exact_share() {
        let mut set = Residency::new(10);
        set.insert(1u8, 6);
        set.insert(2, 5);
        set.begin_frame();
        assert_eq!(set.reclaim(), [1], "8 of 10 bytes is the target, not 0");
        assert_eq!(set.used_bytes(), 5);
    }

    #[test]
    fn keys_used_this_frame_survive_even_over_budget() {
        let mut set = Residency::new(100);
        set.insert(1u8, 80);
        set.insert(2, 80);
        assert!(set.reclaim().is_empty());
        set.begin_frame();
        assert!(set.touch(&2));
        assert!(!set.touch(&9));
        assert_eq!(set.reclaim(), [1]);
        assert!(set.contains(&2) && !set.contains(&1));
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn ties_break_by_key_order() {
        let mut set = Residency::new(30);
        for key in [5u16, 3, 9, 1] {
            set.insert(key, 10);
        }
        set.begin_frame();
        assert_eq!(set.reclaim(), [1, 3]);
        assert_eq!(set.budget_bytes(), 30);
    }

    #[test]
    fn a_smaller_budget_reclaims_at_the_next_pass() {
        let mut set = Residency::new(1000);
        for key in 0..10u32 {
            set.begin_frame();
            set.insert(key, 100);
        }
        set.begin_frame();
        assert!(set.reclaim().is_empty());
        set.set_budget_bytes(500);
        assert_eq!(set.budget_bytes(), 500);
        assert_eq!(set.reclaim(), [0, 1, 2, 3, 4, 5], "down to 85% of 500");
        assert_eq!(set.used_bytes(), 400);
    }

    #[test]
    fn the_upload_limit_can_change_between_frames() {
        let mut meter = UploadMeter::new(4);
        assert!(meter.admit(4));
        assert!(!meter.admit(1));
        meter.set_limit_bytes(8);
        meter.begin_frame();
        assert!(meter.admit(4) && meter.admit(4));
        assert!(!meter.admit(1));
    }

    #[test]
    fn removal_returns_bytes_once() {
        let mut set = Residency::new(10);
        assert!(set.is_empty());
        set.insert('a', 7);
        assert_eq!(set.remove(&'a'), Some(7));
        assert_eq!(set.remove(&'a'), None);
        assert_eq!(set.used_bytes(), 0);
    }

    #[test]
    #[should_panic(expected = "key inserted twice")]
    fn double_inserts_fail_loudly() {
        let mut set = Residency::new(10);
        set.insert(1u8, 1);
        set.insert(1, 1);
    }

    #[test]
    fn the_upload_meter_admits_within_the_cap_and_always_one() {
        let mut meter = UploadMeter::new(8 << 20);
        for _ in 0..8 {
            assert!(meter.admit(1 << 20));
        }
        assert!(!meter.admit(1 << 20));
        assert_eq!(
            (meter.admitted(), meter.deferred(), meter.spent_bytes()),
            (8, 1, 8 << 20)
        );
        meter.begin_frame();
        assert!(
            meter.admit(32 << 20),
            "an oversized first upload still proceeds"
        );
        assert!(!meter.admit(1));
    }
}
