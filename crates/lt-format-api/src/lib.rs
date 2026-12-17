//! The WIT-derived provider traits and native worker wire schema.
//! May use interface bindings and wire types shared by hosts and providers.
//!
//! [`WIT`] is the provider contract. `tests/wit_mirror.rs` checks that the
//! provider types and methods still mirror it.

pub mod archive_head;
mod document;
mod frame;
mod provider;
mod reader;
pub mod scene;
pub mod stream;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod transport;
#[cfg(windows)]
#[path = "transport_windows.rs"]
pub mod transport;
mod types;
pub mod wire;

pub use document::{
    MAX_OUTLINE_DEPTH, MAX_OUTLINE_PAGE, MAX_OUTLINE_TITLE_BYTES, OutlineEntry, OutlinePage,
    PageGeometry, PageView, clamp_title,
};
pub use frame::{ExpectedSize, Frame, FrameBuf, OutputContract, vector_size};
pub use provider::{
    ByteSource, FormatProvider, FrameSink, MAX_PROBE_HEAD, MAX_READ_BYTES, MemberCheckpoint,
    MemberProgress, RegionChunks, SampledRegionLimits, Session,
};
pub use reader::SourceReader;
pub use scene::{ExternalBuffer, SceneBounds, SceneTick, classify_buffer_uri};
pub use types::*;

/// The `lt:format` package source.
pub const WIT: &str = include_str!("../../../wit/lt-format@1/format.wit");

/// The WIT package version this crate mirrors.
pub const API_VERSION: ApiVersion = ApiVersion { major: 1, minor: 0 };

/// A WIT package version as the host checks it at load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApiVersion {
    /// Incompatible changes bump the major.
    pub major: u32,
    /// Optional additions bump the minor.
    pub minor: u32,
}

impl ApiVersion {
    /// Whether a provider built against `self` loads on a host at `host`:
    /// the majors match and the provider's minor is at most the host's.
    #[must_use]
    pub const fn loads_on(self, host: Self) -> bool {
        self.major == host.major && self.minor <= host.minor
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_load_on_same_major_hosts_with_equal_or_newer_minors() {
        let v = |major, minor| ApiVersion { major, minor };
        assert!(v(1, 0).loads_on(v(1, 4)));
        assert!(v(1, 4).loads_on(v(1, 4)));
        assert!(!v(1, 2).loads_on(v(1, 1)));
        assert!(!v(2, 0).loads_on(v(1, 9)));
        assert!(!v(0, 9).loads_on(v(1, 9)));
    }

    #[test]
    fn the_plugin_sdk_ships_this_wit() {
        assert!(
            include_str!("../../../sdk/wit/lt-format@1/format.wit") == WIT,
            "sdk/wit is stale; run `cargo run -p xtask -- plugin sync-wit`"
        );
    }

    #[test]
    fn the_embedded_wit_declares_the_mirrored_version() {
        let declared = format!(
            "package lt:format@{}.{}.0;",
            API_VERSION.major, API_VERSION.minor
        );
        assert!(
            WIT.lines().any(|line| line == declared),
            "{declared} not in the WIT"
        );
    }
}
