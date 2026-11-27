//! Cumulative ancestry budgets for nested books and archives.
//!
//! All limits apply cumulatively across the entire container ancestry tree
//! (outer folder or archive plus every descendant container) and never reset
//! at nested boundaries.

use std::fmt;

/// Default maximum nesting depth below the outermost book (outer = 0).
pub const DEFAULT_MAX_DEPTH: u32 = 8;
/// Default maximum cumulative entries examined across the ancestry.
pub const DEFAULT_MAX_ENTRIES: u64 = 100_000;
/// Default maximum cumulative bytes read across the ancestry (512 MiB).
pub const DEFAULT_MAX_READ_BYTES: u64 = 512 << 20;
/// Default maximum cumulative decompressed bytes across the ancestry (512 MiB).
pub const DEFAULT_MAX_EXPANDED_BYTES: u64 = 512 << 20;
/// Default maximum cumulative expansion ratio once past the grace floor.
pub const DEFAULT_MAX_EXPANSION_RATIO: u32 = 100;
/// Default maximum cumulative disk bytes written to the private spool (256 MiB).
pub const DEFAULT_MAX_SPOOL_BYTES: u64 = 256 << 20;
/// Expanded bytes tolerated before enforcing `max_expansion_ratio` (64 KiB).
pub const RATIO_GRACE_BYTES: u64 = 64 << 10;

/// Hard upper bound for opting into deeper nesting.
pub const HARD_MAX_DEPTH: u32 = 64;
/// Hard upper bound for opting into more cumulative entries.
pub const HARD_MAX_ENTRIES: u64 = 10_000_000;
/// Hard upper bound for opting into larger byte budgets (64 GiB).
pub const HARD_MAX_BYTES: u64 = 64 << 30;
/// Hard upper bound for opting into higher expansion ratios.
pub const HARD_MAX_EXPANSION_RATIO: u32 = 10_000;

/// Cumulative limits shared across an entire nested book ancestry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NestedArchiveLimits {
    /// Maximum nesting levels below the outer container (outer container = 0).
    pub max_depth: u32,
    /// Maximum cumulative entries examined across outer and inner containers.
    pub max_entries: u64,
    /// Maximum cumulative bytes read across all sources in the ancestry.
    pub max_read_bytes: u64,
    /// Maximum cumulative decompressed bytes produced across the ancestry.
    pub max_expanded_bytes: u64,
    /// Maximum ratio of cumulative expanded bytes to physical compressed input bytes.
    pub max_expansion_ratio: u32,
    /// Maximum cumulative disk bytes written to the book's private spool.
    pub max_spool_bytes: u64,
}

impl NestedArchiveLimits {
    /// Safe default limits enforced unless the user explicitly opts into raising them.
    pub const DEFAULT: Self = Self {
        max_depth: DEFAULT_MAX_DEPTH,
        max_entries: DEFAULT_MAX_ENTRIES,
        max_read_bytes: DEFAULT_MAX_READ_BYTES,
        max_expanded_bytes: DEFAULT_MAX_EXPANDED_BYTES,
        max_expansion_ratio: DEFAULT_MAX_EXPANSION_RATIO,
        max_spool_bytes: DEFAULT_MAX_SPOOL_BYTES,
    };

    /// Clamps every limit to at most [`Self::DEFAULT`], preserving any tighter user caps.
    #[must_use]
    pub const fn clamp_to_defaults(self) -> Self {
        Self {
            max_depth: min_u32(self.max_depth, Self::DEFAULT.max_depth),
            max_entries: min_u64(self.max_entries, Self::DEFAULT.max_entries),
            max_read_bytes: min_u64(self.max_read_bytes, Self::DEFAULT.max_read_bytes),
            max_expanded_bytes: min_u64(self.max_expanded_bytes, Self::DEFAULT.max_expanded_bytes),
            max_expansion_ratio: min_u32(
                self.max_expansion_ratio,
                Self::DEFAULT.max_expansion_ratio,
            ),
            max_spool_bytes: min_u64(self.max_spool_bytes, Self::DEFAULT.max_spool_bytes),
        }
    }

    /// Whether any configured limit exceeds [`Self::DEFAULT`].
    #[must_use]
    pub const fn raises_defaults(self) -> bool {
        self.max_depth > Self::DEFAULT.max_depth
            || self.max_entries > Self::DEFAULT.max_entries
            || self.max_read_bytes > Self::DEFAULT.max_read_bytes
            || self.max_expanded_bytes > Self::DEFAULT.max_expanded_bytes
            || self.max_expansion_ratio > Self::DEFAULT.max_expansion_ratio
            || self.max_spool_bytes > Self::DEFAULT.max_spool_bytes
    }

    /// Checks that every limit is positive and within hard safety bounds.
    ///
    /// # Errors
    ///
    /// Returns the name of the first invalid limit and its allowed range.
    pub fn validate(self) -> Result<(), &'static str> {
        if !(1..=HARD_MAX_DEPTH).contains(&self.max_depth) {
            return Err("MaxDepth must be between 1 and 64");
        }
        if !(1..=HARD_MAX_ENTRIES).contains(&self.max_entries) {
            return Err("MaxEntries must be between 1 and 10000000");
        }
        if !(1..=HARD_MAX_BYTES).contains(&self.max_read_bytes) {
            return Err("MaxReadBytes must be between 1 and 68719476736");
        }
        if !(1..=HARD_MAX_BYTES).contains(&self.max_expanded_bytes) {
            return Err("MaxExpandedBytes must be between 1 and 68719476736");
        }
        if !(1..=HARD_MAX_EXPANSION_RATIO).contains(&self.max_expansion_ratio) {
            return Err("MaxExpansionRatio must be between 1 and 10000");
        }
        if !(1..=HARD_MAX_BYTES).contains(&self.max_spool_bytes) {
            return Err("MaxSpoolBytes must be between 1 and 68719476736");
        }
        Ok(())
    }

    /// Expanded bytes tolerated before enforcing `max_expansion_ratio`.
    #[must_use]
    pub const fn ratio_grace_bytes(self) -> u64 {
        RATIO_GRACE_BYTES
    }
}

impl Default for NestedArchiveLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

const fn min_u32(a: u32, b: u32) -> u32 {
    if a < b { a } else { b }
}

const fn min_u64(a: u64, b: u64) -> u64 {
    if a < b { a } else { b }
}

/// Which cumulative ancestry limit stopped opening or reading a nested archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BudgetLimit {
    /// Nesting depth exceeded `max_depth`.
    Depth {
        /// Nesting level attempted (outer container = 0).
        depth: u32,
        /// Configured maximum depth.
        limit: u32,
    },
    /// Cumulative entries across the ancestry exceeded `max_entries`.
    Entries {
        /// Cumulative entry count reached or attempted.
        count: u64,
        /// Configured maximum entry count.
        limit: u64,
    },
    /// Cumulative bytes read across the ancestry exceeded `max_read_bytes`.
    ReadBytes {
        /// Cumulative bytes read or attempted.
        bytes: u64,
        /// Configured maximum read bytes.
        limit: u64,
    },
    /// Cumulative decompressed output exceeded `max_expanded_bytes`.
    ExpandedBytes {
        /// Cumulative expanded bytes produced or attempted.
        bytes: u64,
        /// Configured maximum expanded bytes.
        limit: u64,
    },
    /// Cumulative expansion ratio exceeded `max_expansion_ratio`.
    ExpansionRatio {
        /// Cumulative expanded bytes produced.
        expanded: u64,
        /// Physical compressed input bytes read.
        compressed: u64,
        /// Configured maximum ratio.
        limit: u32,
    },
    /// Cumulative private spool disk bytes exceeded `max_spool_bytes`.
    SpoolBytes {
        /// Cumulative disk bytes written or attempted.
        bytes: u64,
        /// Configured maximum spool bytes.
        limit: u64,
    },
}

impl fmt::Display for BudgetLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Depth { depth, limit } => {
                write!(f, "nested archive depth {depth} exceeds limit of {limit}")
            }
            Self::Entries { count, limit } => {
                write!(
                    f,
                    "cumulative archive entries {count} exceed limit of {limit}"
                )
            }
            Self::ReadBytes { bytes, limit } => {
                write!(
                    f,
                    "cumulative archive reads {bytes} bytes exceed limit of {limit}"
                )
            }
            Self::ExpandedBytes { bytes, limit } => {
                write!(
                    f,
                    "cumulative expanded output {bytes} bytes exceed limit of {limit}"
                )
            }
            Self::ExpansionRatio {
                expanded,
                compressed,
                limit,
            } => write!(
                f,
                "archive expansion ratio ({expanded} expanded from {compressed} compressed bytes) exceeds limit of {limit}x"
            ),
            Self::SpoolBytes { bytes, limit } => {
                write!(
                    f,
                    "private spool size {bytes} bytes exceeds quota of {limit}"
                )
            }
        }
    }
}

impl std::error::Error for BudgetLimit {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_clamping_caps_raised_values_only() {
        let defaults = NestedArchiveLimits::default();
        assert_eq!(defaults, NestedArchiveLimits::DEFAULT);
        assert!(defaults.validate().is_ok());
        assert!(!defaults.raises_defaults());
        assert_eq!(defaults.ratio_grace_bytes(), RATIO_GRACE_BYTES);

        let mixed = NestedArchiveLimits {
            max_depth: 16,
            max_entries: 500,
            max_read_bytes: DEFAULT_MAX_READ_BYTES * 2,
            max_expanded_bytes: 1024,
            max_expansion_ratio: 200,
            max_spool_bytes: 2048,
        };
        assert!(mixed.validate().is_ok());
        assert!(mixed.raises_defaults());
        assert_eq!(
            mixed.clamp_to_defaults(),
            NestedArchiveLimits {
                max_depth: DEFAULT_MAX_DEPTH,
                max_entries: 500,
                max_read_bytes: DEFAULT_MAX_READ_BYTES,
                max_expanded_bytes: 1024,
                max_expansion_ratio: DEFAULT_MAX_EXPANSION_RATIO,
                max_spool_bytes: 2048,
            }
        );
    }

    #[test]
    fn validation_rejects_zero_and_over_hard_cap_limits() {
        for invalid in [
            NestedArchiveLimits {
                max_depth: 0,
                ..NestedArchiveLimits::DEFAULT
            },
            NestedArchiveLimits {
                max_depth: HARD_MAX_DEPTH + 1,
                ..NestedArchiveLimits::DEFAULT
            },
            NestedArchiveLimits {
                max_entries: 0,
                ..NestedArchiveLimits::DEFAULT
            },
            NestedArchiveLimits {
                max_entries: HARD_MAX_ENTRIES + 1,
                ..NestedArchiveLimits::DEFAULT
            },
            NestedArchiveLimits {
                max_read_bytes: 0,
                ..NestedArchiveLimits::DEFAULT
            },
            NestedArchiveLimits {
                max_read_bytes: HARD_MAX_BYTES + 1,
                ..NestedArchiveLimits::DEFAULT
            },
            NestedArchiveLimits {
                max_expanded_bytes: 0,
                ..NestedArchiveLimits::DEFAULT
            },
            NestedArchiveLimits {
                max_expanded_bytes: HARD_MAX_BYTES + 1,
                ..NestedArchiveLimits::DEFAULT
            },
            NestedArchiveLimits {
                max_expansion_ratio: 0,
                ..NestedArchiveLimits::DEFAULT
            },
            NestedArchiveLimits {
                max_expansion_ratio: HARD_MAX_EXPANSION_RATIO + 1,
                ..NestedArchiveLimits::DEFAULT
            },
            NestedArchiveLimits {
                max_spool_bytes: 0,
                ..NestedArchiveLimits::DEFAULT
            },
            NestedArchiveLimits {
                max_spool_bytes: HARD_MAX_BYTES + 1,
                ..NestedArchiveLimits::DEFAULT
            },
        ] {
            assert!(invalid.validate().is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn budget_limit_messages_name_the_limit() {
        let cases = [
            BudgetLimit::Depth { depth: 9, limit: 8 },
            BudgetLimit::Entries {
                count: 100_001,
                limit: 100_000,
            },
            BudgetLimit::ReadBytes {
                bytes: 10,
                limit: 8,
            },
            BudgetLimit::ExpandedBytes {
                bytes: 20,
                limit: 16,
            },
            BudgetLimit::ExpansionRatio {
                expanded: 1000,
                compressed: 2,
                limit: 100,
            },
            BudgetLimit::SpoolBytes {
                bytes: 50,
                limit: 32,
            },
        ];
        for limit in cases {
            assert!(!limit.to_string().is_empty());
            let err: &dyn std::error::Error = &limit;
            assert!(err.source().is_none());
        }
    }
}
