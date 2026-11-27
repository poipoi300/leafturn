//! The process-wide budget for sprites tracked in window atlases.
//!
//! Three counters stay apart (PLAN §4.4):
//!
//! - **CPU leases** are decoded bytes the still scheduler reserves. They live
//!   in `lt-sched` and are not counted here.
//! - **Tracked atlas sprites** are the app-owned texels each window has
//!   uploaded and not dropped. This budget bounds their sum across every
//!   window and page: 256 MiB by default, 96 MiB in the low-memory profile
//!   (spike B's decision).
//! - **Driver memory** (swapchains, partly filled 1024² atlas pages, driver
//!   allocations) is not app-owned and cannot be capped here. Probes measure
//!   it from the OS.
//!
//! Only the window that owns a sprite can drop it, so the cap is split into
//! fixed shares instead of pooled: each window gets an equal part of the cap,
//! and a window's pages divide that part. A share changes only when a window
//! or page appears or goes, and a holder shrinks to its new share the next
//! time it paints. The sum of shares never exceeds the cap; sprites the
//! current frame draws are exempt from eviction (see [`crate::residency`]),
//! so a share can be overrun by one frame's working set.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::geom::Rect;
use crate::pyramid::Pyramid;

const MIB: u64 = 1 << 20;

/// The refresh period the per-frame allowance is quoted against.
const NOMINAL_FRAME: Duration = Duration::from_nanos(16_666_667);
/// The most frames' worth of allowance one paint may collect, however long
/// the UI thread stalled: more would turn a late frame into a later one.
const BURST_FRAMES: u32 = 4;

/// Tracked sprite bytes and the new-upload allowance of the whole process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtlasLimits {
    /// Bytes of sprites all windows may hold in their atlases.
    pub tracked_bytes: u64,
    /// Bytes of new atlas uploads all windows may start in one frame.
    pub upload_bytes_per_frame: u64,
}

impl AtlasLimits {
    /// The default profile: 256 MiB tracked, 32 MiB of uploads per refresh.
    /// PLAN §5.1 started at 8 MiB per frame; at two 4K windows that floor
    /// deferred decoded tiles for whole seconds (see `docs/atlas-budget`).
    pub const DEFAULT: Self = Self {
        tracked_bytes: 256 * MIB,
        upload_bytes_per_frame: 32 * MIB,
    };

    /// The 192 MiB host profile: 96 MiB tracked.
    pub const LOW_MEMORY: Self = Self {
        tracked_bytes: 96 * MIB,
        upload_bytes_per_frame: 32 * MIB,
    };
}

impl AtlasLimits {
    /// Refresh periods of upload credit that one upload of `bytes` spends.
    ///
    /// A paint admits its first upload whatever its size, so an image larger
    /// than one frame's allowance still appears in the paint that asks for
    /// it; the credit then stays in debt, and other uploads wait, for the
    /// rest of these refreshes. A full-resolution 2560 × 1440 compositor
    /// frame (14.1 MiB) or its 18 sprites (18 MiB) spend one refresh at the
    /// default 32 MiB; at the original 8 MiB they spent two and three.
    #[must_use]
    pub const fn refreshes_to_upload(self, bytes: u64) -> u64 {
        if self.upload_bytes_per_frame == 0 {
            return 0;
        }
        bytes.div_ceil(self.upload_bytes_per_frame)
    }

    /// The most decoded sprite bytes the process can hold in RAM when its
    /// CPU sprite caches hold `cpu_cache_bytes`.
    ///
    /// GPUI 0.3.12 has no way to free an image's CPU bytes once they are in
    /// an atlas (`docs/atlas-budget/README.md`, #156), so every tracked atlas
    /// sprite also keeps its bytes in RAM, whether or not a CPU cache still
    /// counts it. The wgpu atlas also copies each new upload and keeps the
    /// copy until the next presented frame flushes it, so up to one burst of
    /// upload credit is staged on top. That term assumes each paint is
    /// presented (GPUI skips the flush when the surface is lost or occluded)
    /// and leaves out compositor frames, which the budget does not pace.
    #[must_use]
    pub const fn sprite_ram_ceiling(self, cpu_cache_bytes: u64) -> u64 {
        cpu_cache_bytes
            .saturating_add(self.tracked_bytes)
            .saturating_add(
                self.upload_bytes_per_frame
                    .saturating_mul(BURST_FRAMES as u64),
            )
    }
}

impl Default for AtlasLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug)]
struct Holder {
    window: u64,
    used: u64,
}

/// Who holds atlas sprites, and the shares of the cap they are entitled to.
#[derive(Clone, Debug)]
pub struct AtlasBudget {
    limits: AtlasLimits,
    holders: BTreeMap<u64, Holder>,
    /// Upload credit in bytes. It refills with time at the nominal rate of
    /// one frame's allowance per refresh period and can go negative when a
    /// paint is admitted its first sprite regardless.
    credit: i128,
    refilled: Option<Duration>,
}

impl AtlasBudget {
    /// Creates a budget with nothing held.
    #[must_use]
    pub const fn new(limits: AtlasLimits) -> Self {
        Self {
            limits,
            holders: BTreeMap::new(),
            credit: 0,
            refilled: None,
        }
    }

    /// The limits in force.
    #[must_use]
    pub const fn limits(&self) -> AtlasLimits {
        self.limits
    }

    /// Enrols a holder, one page's atlas in one window. Enrolling again moves
    /// the holder to `window` and keeps what it reported.
    pub fn enrol(&mut self, holder: u64, window: u64) {
        self.holders
            .entry(holder)
            .and_modify(|entry| entry.window = window)
            .or_insert(Holder { window, used: 0 });
    }

    /// Removes a holder and everything it reported.
    pub fn leave(&mut self, holder: u64) {
        self.holders.remove(&holder);
    }

    /// Records the bytes a holder's atlas now holds.
    ///
    /// # Panics
    ///
    /// Panics when the holder is not enrolled: a report from a stranger
    /// would hide bytes from the total.
    pub fn report(&mut self, holder: u64, used: u64) {
        self.holders
            .get_mut(&holder)
            .expect("only an enrolled holder reports")
            .used = used;
    }

    /// The upload credit in bytes, negative while the process is in debt.
    #[must_use]
    pub fn credit_bytes(&self) -> i128 {
        self.credit
    }

    /// Bytes every holder reports, in total.
    #[must_use]
    pub fn tracked_bytes(&self) -> u64 {
        self.holders.values().map(|holder| holder.used).sum()
    }

    /// Windows with at least one holder.
    #[must_use]
    pub fn windows(&self) -> usize {
        let mut windows: Vec<_> = self.holders.values().map(|holder| holder.window).collect();
        windows.sort_unstable();
        windows.dedup();
        windows.len()
    }

    /// The bytes a holder may keep: its window's equal part of the cap,
    /// divided among that window's holders. A stranger has no share.
    #[must_use]
    pub fn share(&self, holder: u64) -> u64 {
        let Some(entry) = self.holders.get(&holder) else {
            return 0;
        };
        let in_window = self
            .holders
            .values()
            .filter(|other| other.window == entry.window)
            .count();
        let windows = self.windows();
        self.limits.tracked_bytes / windows as u64 / in_window as u64
    }

    /// Brings the upload credit up to `now`, the time since any fixed start.
    /// The clock it keeps never runs backwards, so an earlier reading is
    /// ignored and earns nothing.
    fn refill(&mut self, now: Duration) {
        let last = self.refilled.unwrap_or(now);
        self.refilled = Some(last.max(now));
        let elapsed = now.saturating_sub(last);
        let per_frame = i128::from(self.limits.upload_bytes_per_frame);
        let earned = per_frame * i128::try_from(elapsed.as_nanos()).unwrap_or(i128::MAX)
            / i128::try_from(NOMINAL_FRAME.as_nanos()).expect("a frame is short");
        let burst = per_frame * i128::from(BURST_FRAMES);
        self.credit = (self.credit + earned).min(burst);
    }

    /// New upload bytes a holder may start in the paint beginning at `now`.
    ///
    /// The process earns one frame's allowance per refresh period, so a paint
    /// after a long gap may send up to four frames' worth, and two windows
    /// cannot double the bytes sent to the GPU in one refresh: the credit is
    /// split among windows, then among a window's pages. A paint always gets
    /// at least its split of one frame's allowance, so uploads cannot starve,
    /// and a stranger is unpaced.
    pub fn begin_upload(&mut self, holder: u64, now: Duration) -> u64 {
        self.refill(now);
        if !self.holders.contains_key(&holder) {
            return self.limits.upload_bytes_per_frame;
        }
        let split = (self.windows() as u64) * self.holders_in_window(holder);
        let granted = u64::try_from(self.credit.max(0)).unwrap_or(u64::MAX);
        granted.max(self.limits.upload_bytes_per_frame) / split
    }

    /// Charges the bytes a paint uploaded against the credit.
    pub fn spent_upload(&mut self, bytes: u64) {
        self.credit -= i128::from(bytes);
    }

    fn holders_in_window(&self, holder: u64) -> u64 {
        let window = self.holders[&holder].window;
        self.holders
            .values()
            .filter(|other| other.window == window)
            .count() as u64
    }
}

/// Share of a holder's bytes the visible detail tiles may take when a level
/// is first given up for a coarser one. The rest holds the pinned top tile and
/// the fallbacks standing in for gaps.
const DETAIL_PERCENT: u64 = 80;
/// Share the finer level must fit in before a holder returns to it, so a pan
/// that changes the tile count by one cannot flip the level every frame.
const RETURN_PERCENT: u64 = 60;

/// The finest level at or above `level` whose tiles over `visible` (a source
/// rectangle) fit a holder's `share` of the cap, so one frame's working set,
/// which eviction cannot touch, stays inside it. `held` is the level this
/// returned last time it gave one up: a level finer than it must fit with
/// margin ([`RETURN_PERCENT`]) before it is drawn again. The top level is
/// always allowed: it is one tile.
#[must_use]
pub fn level_within_share(
    pyramid: &Pyramid,
    visible: &Rect,
    level: u8,
    share: u64,
    held: Option<u8>,
) -> u8 {
    let sprite = u128::from(pyramid.grid().sprite_bytes());
    let allowed = |candidate: u8| {
        let percent = if held.is_some_and(|held| candidate < held) {
            RETURN_PERCENT
        } else {
            DETAIL_PERCENT
        };
        u128::from(share) * u128::from(percent) / 100
            >= pyramid.tiles_covering(candidate, visible).len() as u128 * sprite
    };
    (level..pyramid.top_level())
        .find(|&candidate| allowed(candidate))
        .unwrap_or_else(|| pyramid.top_level())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pyramid::TileGrid;

    #[test]
    fn a_level_given_up_returns_only_with_margin_so_a_pan_cannot_flip_it() {
        let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
        let visible = Rect::new(5000.0, 5000.0, 8840.0, 7160.0);
        // 54 tiles at level 0: over 80% of 64 MiB, so level 1 is drawn.
        assert_eq!(level_within_share(&pyramid, &visible, 0, 64 << 20, None), 1);
        // At 68 MiB level 0 fits with the first rule (54 ≤ 54.4) but not with
        // the return margin (54 > 40.8): a holder that gave it up stays coarse.
        assert_eq!(level_within_share(&pyramid, &visible, 0, 68 << 20, None), 0);
        assert_eq!(
            level_within_share(&pyramid, &visible, 0, 68 << 20, Some(1)),
            1
        );
        // With room to spare it returns to level 0.
        assert_eq!(
            level_within_share(&pyramid, &visible, 0, 128 << 20, Some(1)),
            0
        );
        // The margin applies only to levels finer than the one held.
        assert_eq!(
            level_within_share(&pyramid, &visible, 1, 68 << 20, Some(1)),
            1
        );
        // A level that is itself the one held needs only the first rule: 20
        // tiles fit 80% of 30 MiB (24 MiB) but not the 60% margin (18 MiB).
        assert_eq!(
            level_within_share(&pyramid, &visible, 1, 30 << 20, Some(1)),
            1
        );
    }

    #[test]
    fn a_working_set_over_the_share_steps_to_a_coarser_level() {
        let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
        // A 4K viewport at 100% covers 9 × 6 tiles of level 0, and fewer above.
        let visible = Rect::new(5000.0, 5000.0, 8840.0, 7160.0);
        let tiles = |level| pyramid.tiles_covering(level, &visible).len() as u64;
        assert_eq!((tiles(0), tiles(1)), (54, 20));
        let at = |share_mib: u64| level_within_share(&pyramid, &visible, 0, share_mib << 20, None);
        assert_eq!(at(256), 0);
        assert_eq!(at(68), 0, "54 MiB is within 80% of 68");
        assert_eq!(at(64), 1, "54 MiB is over 80% of 64; level 1 needs 20 MiB");
        assert_eq!(
            at(1),
            pyramid.top_level(),
            "nothing fits: the single top tile"
        );
        assert_eq!(
            level_within_share(&pyramid, &visible, 2, 1 << 30, None),
            2,
            "never finer than the quality level asked for"
        );
    }

    #[test]
    fn profiles_match_spike_b_and_the_plan() {
        assert_eq!(AtlasLimits::default(), AtlasLimits::DEFAULT);
        assert_eq!(AtlasLimits::DEFAULT.tracked_bytes, 256 << 20);
        assert_eq!(AtlasLimits::LOW_MEMORY.tracked_bytes, 96 << 20);
        assert_eq!(AtlasLimits::DEFAULT.upload_bytes_per_frame, 32 << 20);
    }

    #[test]
    fn full_resolution_1440p_frames_spend_one_refresh_of_the_default_allowance() {
        let whole = |width: u64, height: u64| width * height * 4;
        let tiled = |width: u32, height: u32| {
            let level = Pyramid::new(width, height, TileGrid::DEFAULT).level(0);
            u64::from(level.cols * level.rows) * TileGrid::DEFAULT.sprite_bytes()
        };
        // A rung-2 or rung-3 frame re-enters GPUI as one image; cut into
        // atlas sprites it would be 6 × 3 of them.
        assert_eq!(whole(2560, 1440), 14_745_600);
        assert_eq!(tiled(2560, 1440), 18 << 20);
        for limits in [AtlasLimits::DEFAULT, AtlasLimits::LOW_MEMORY] {
            assert_eq!(limits.refreshes_to_upload(whole(2560, 1440)), 1);
            assert_eq!(limits.refreshes_to_upload(tiled(2560, 1440)), 1);
            // A 4K frame still fits one refresh as one image, but not as 40 sprites.
            assert_eq!(limits.refreshes_to_upload(whole(3840, 2160)), 1);
            assert_eq!(limits.refreshes_to_upload(tiled(3840, 2160)), 2);
        }
        assert_eq!(PACED.refreshes_to_upload(whole(2560, 1440)), 2);
        assert_eq!(PACED.refreshes_to_upload(tiled(2560, 1440)), 3);
        let unpaced = AtlasLimits {
            upload_bytes_per_frame: 0,
            ..AtlasLimits::DEFAULT
        };
        assert_eq!(unpaced.refreshes_to_upload(1 << 20), 0);
    }

    #[test]
    fn the_ram_ceiling_counts_atlas_sprites_and_staged_uploads_beside_the_cache() {
        let cache = 224 << 20;
        assert_eq!(
            AtlasLimits::DEFAULT.sprite_ram_ceiling(cache),
            (224 + 256 + 4 * 32) << 20
        );
        assert_eq!(
            AtlasLimits::LOW_MEMORY.sprite_ram_ceiling(cache),
            (224 + 96 + 4 * 32) << 20
        );
        assert_eq!(
            AtlasLimits::DEFAULT.sprite_ram_ceiling(u64::MAX),
            u64::MAX,
            "saturates"
        );
    }

    #[test]
    fn shares_split_by_window_first_and_then_by_page() {
        let mut budget = AtlasBudget::new(AtlasLimits::DEFAULT);
        budget.enrol(1, 10);
        assert_eq!(budget.share(1), 256 << 20);
        budget.enrol(2, 10);
        assert_eq!(budget.share(1), 128 << 20, "a facing page halves the share");
        budget.enrol(3, 20);
        assert_eq!(budget.share(1), 64 << 20);
        assert_eq!(
            budget.share(3),
            128 << 20,
            "a lone page owns its window's part"
        );
        let shares: u64 = [1, 2, 3].map(|holder| budget.share(holder)).iter().sum();
        assert_eq!(shares, 256 << 20, "shares add up to the cap");
        budget.leave(2);
        assert_eq!(budget.share(1), 128 << 20);
        assert_eq!(budget.share(2), 0, "a stranger has no share");
    }

    #[test]
    fn shares_never_exceed_the_cap_for_awkward_counts() {
        for windows in 1..=7_u64 {
            for pages in 1..=3_u64 {
                let mut budget = AtlasBudget::new(AtlasLimits::LOW_MEMORY);
                let mut holder = 0;
                for window in 0..windows {
                    for _ in 0..pages {
                        budget.enrol(holder, window);
                        holder += 1;
                    }
                }
                let total: u64 = (0..holder).map(|id| budget.share(id)).sum();
                assert!(total <= 96 << 20, "{windows} windows × {pages} pages");
                assert!(
                    total > (96 << 20) - holder,
                    "rounding loses under a byte each"
                );
            }
        }
    }

    #[test]
    fn tracked_bytes_sum_every_holder_and_forget_departures() {
        let mut budget = AtlasBudget::new(AtlasLimits::DEFAULT);
        budget.enrol(1, 10);
        budget.enrol(2, 20);
        budget.report(1, 5 << 20);
        budget.report(2, 7 << 20);
        assert_eq!(budget.tracked_bytes(), 12 << 20);
        budget.leave(1);
        assert_eq!(budget.tracked_bytes(), 7 << 20);
        budget.enrol(2, 30);
        assert_eq!(budget.tracked_bytes(), 7 << 20, "moving keeps the report");
        assert_eq!(budget.windows(), 1);
    }

    /// The pacer's arithmetic is checked at 8 MiB per frame, as PLAN §5.1 began.
    const PACED: AtlasLimits = AtlasLimits {
        tracked_bytes: 256 << 20,
        upload_bytes_per_frame: 8 << 20,
    };
    const FRAME: Duration = Duration::from_nanos(16_666_667);

    #[test]
    fn a_paint_always_gets_one_frames_allowance_and_a_stranger_is_unpaced() {
        let mut budget = AtlasBudget::new(PACED);
        assert_eq!(budget.begin_upload(9, Duration::ZERO), 8 << 20);
        budget.enrol(1, 10);
        assert_eq!(budget.begin_upload(1, Duration::ZERO), 8 << 20);
        budget.enrol(2, 20);
        assert_eq!(budget.begin_upload(1, Duration::ZERO), 4 << 20);
        budget.enrol(3, 20);
        assert_eq!(budget.begin_upload(3, Duration::ZERO), 2 << 20);
        assert_eq!(budget.limits(), PACED);
    }

    #[test]
    fn a_late_frame_collects_the_credit_it_missed_up_to_four_frames() {
        let mut budget = AtlasBudget::new(PACED);
        budget.enrol(1, 10);
        let mut now = Duration::ZERO;
        budget.begin_upload(1, now);
        for (late, expected) in [(2, 16), (3, 24), (4, 32), (20, 32)] {
            now += FRAME * late;
            let granted = budget.begin_upload(1, now);
            assert_eq!(granted >> 20, expected, "{late} frames late");
            budget.spent_upload(granted);
        }
    }

    #[test]
    fn credit_is_spent_by_every_window_and_debt_is_repaid_by_time() {
        let mut budget = AtlasBudget::new(PACED);
        budget.enrol(1, 10);
        budget.enrol(2, 20);
        let mut now = Duration::ZERO;
        budget.begin_upload(1, now);
        budget.spent_upload(20 << 20);
        now += FRAME;
        assert_eq!(
            budget.begin_upload(2, now) >> 20,
            4,
            "overdrawn: the floor of one frame's split remains"
        );
        now += FRAME * 3;
        // Debt of 12 MiB after the first refill, repaid by three more frames.
        assert_eq!(budget.begin_upload(2, now) >> 20, 6);
    }

    #[test]
    fn an_earlier_clock_reading_earns_nothing_and_does_not_rewind_the_clock() {
        let mut budget = AtlasBudget::new(PACED);
        budget.enrol(1, 10);
        budget.begin_upload(1, FRAME * 10);
        assert_eq!(budget.begin_upload(1, FRAME), 8 << 20);
        // One frame later than the latest reading earns one frame, not ten.
        assert_eq!(budget.begin_upload(1, FRAME * 11) >> 20, 8);
    }

    #[test]
    #[should_panic(expected = "only an enrolled holder reports")]
    fn strangers_cannot_report() {
        AtlasBudget::new(AtlasLimits::DEFAULT).report(1, 1);
    }
}
