//! `DateTime` values as `System.Text.Json` writes them.

use lt_catalog::library::Timestamp;

/// Parses an ISO 8601 date-time that carries a UTC offset.
///
/// NeeView stamps records with `DateTime.Now`, which serialises with the local
/// offset. A value without an offset names no instant and yields `None`.
#[must_use]
pub fn parse_instant(text: &str) -> Option<Timestamp> {
    let instant: jiff::Timestamp = text.parse().ok()?;
    i64::try_from(instant.as_nanosecond() / 100)
        .ok()
        .map(Timestamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_resolve_to_the_same_instant_at_tick_resolution() {
        let tokyo = parse_instant("2026-08-01T21:14:03.1234567+09:00").unwrap();
        let utc = parse_instant("2026-08-01T12:14:03.1234567Z").unwrap();
        assert_eq!(tokyo, utc);
        assert_eq!(tokyo.0 % 10_000_000, 1_234_567);
    }

    #[test]
    fn a_time_without_offset_is_not_an_instant() {
        assert_eq!(parse_instant("2026-08-01T21:14:03"), None);
        assert_eq!(parse_instant("yesterday"), None);
    }
}
