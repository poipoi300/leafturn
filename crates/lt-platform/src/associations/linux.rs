//! FreeDesktop MIME metadata for the desktop entry.

use super::supported_mime_types;

/// The catalog rendered as the desktop entry's `MimeType=` line.
pub fn desktop_mime_type_line() -> String {
    let mut line = "MimeType=".to_owned();
    for mime in supported_mime_types() {
        line.push_str(mime);
        line.push(';');
    }
    line
}

/// Whether a parsed list contains exactly the catalog MIME types in order.
pub fn desktop_mime_types_match(listed: &[&str]) -> bool {
    listed.iter().copied().eq(supported_mime_types())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_line_round_trips_and_the_validator_detects_drift() {
        let line = desktop_mime_type_line();
        let list = line
            .strip_prefix("MimeType=")
            .unwrap()
            .strip_suffix(';')
            .unwrap();
        let mut parsed: Vec<_> = list.split(';').collect();
        assert!(desktop_mime_types_match(&parsed));
        parsed[0] = "image/png";
        assert!(!desktop_mime_types_match(&parsed));
    }
}
