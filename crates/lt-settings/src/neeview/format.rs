//! The `Name/major.minor.build` stamp every NeeView save file starts with.
//!
//! Parsing and ordering follow `NeeView/Config/FormatVersion.cs` (46.3).

use std::fmt;

/// A parsed `Format` property.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatVersion {
    /// Format family, for example `NeeView.History`.
    pub name: String,
    /// Major, minor and build numbers; missing components are 0 as upstream.
    pub number: (u32, u32, u32),
}

/// Why a `Format` string was rejected.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FormatError {
    /// The file has no `Format` property; upstream refuses to load it.
    #[error("`Format` is missing or not a string")]
    Missing,
    /// A version component is not a non-negative integer.
    #[error("`Format` {text:?} has a non-numeric version component")]
    NotNumeric {
        /// The offending value.
        text: String,
    },
    /// The file belongs to a different format family.
    #[error("`Format` {found:?} is not one of {expected:?}")]
    UnexpectedName {
        /// The family the file declares.
        found: String,
        /// The families this file may declare.
        expected: Vec<String>,
    },
}

impl FormatVersion {
    /// Parses `Name/1.2.3`; the version and its trailing components are optional.
    pub fn parse(text: &str) -> Result<Self, FormatError> {
        let (name, version) = match text.trim().split_once('/') {
            Some((name, version)) => (name.trim(), version.trim()),
            None => (text.trim(), ""),
        };
        let mut number = [0u32; 3];
        if !version.is_empty() {
            for (slot, component) in number.iter_mut().zip(version.split('.')) {
                *slot = component.parse().map_err(|_| FormatError::NotNumeric {
                    text: text.to_owned(),
                })?;
            }
        }
        Ok(Self {
            name: name.to_owned(),
            number: (number[0], number[1], number[2]),
        })
    }

    /// Reads the `Format` property of a save file and checks its family.
    pub fn of(document: &serde_json::Value, expected: &[&str]) -> Result<Self, FormatError> {
        let text = document
            .get("Format")
            .and_then(serde_json::Value::as_str)
            .ok_or(FormatError::Missing)?;
        let format = Self::parse(text)?;
        if !expected.contains(&format.name.as_str()) {
            return Err(FormatError::UnexpectedName {
                found: format.name,
                expected: expected.iter().map(|&name| name.to_owned()).collect(),
            });
        }
        Ok(format)
    }

    /// Whether the file was written before the given version.
    #[must_use]
    pub fn before(&self, major: u32, minor: u32, build: u32) -> bool {
        self.number < (major, minor, build)
    }

    /// Whether the file was written by the given version or an earlier one.
    #[must_use]
    pub fn up_to(&self, major: u32, minor: u32, build: u32) -> bool {
        self.number <= (major, minor, build)
    }
}

impl fmt::Display for FormatVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (major, minor, build) = self.number;
        write!(formatter, "{}/{major}.{minor}.{build}", self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_full_and_shortened_versions() {
        let full = FormatVersion::parse("NeeView.History/46.3.4411").unwrap();
        assert_eq!(
            (full.name.as_str(), full.number),
            ("NeeView.History", (46, 3, 4411))
        );
        assert_eq!(
            FormatVersion::parse(" NeeView / 39 ").unwrap().number,
            (39, 0, 0)
        );
        assert_eq!(
            FormatVersion::parse("NeeViewPlaylist.1").unwrap().number,
            (0, 0, 0)
        );
        assert_eq!(full.to_string(), "NeeView.History/46.3.4411");
    }

    #[test]
    fn orders_by_major_then_minor_then_build() {
        let alpha = FormatVersion::parse("NeeView/46.0.4209").unwrap();
        assert!(alpha.up_to(46, 0, 4209));
        assert!(!alpha.before(46, 0, 4209));
        assert!(alpha.before(46, 1, 0));
        assert!(!alpha.up_to(45, 9, 9999));
    }

    #[test]
    fn rejects_missing_non_numeric_and_foreign_formats() {
        assert_eq!(
            FormatVersion::of(&json!({}), &["NeeView"]),
            Err(FormatError::Missing)
        );
        assert_eq!(
            FormatVersion::of(&json!({"Format": 3}), &["NeeView"]),
            Err(FormatError::Missing)
        );
        assert!(matches!(
            FormatVersion::parse("NeeView/4x.0"),
            Err(FormatError::NotNumeric { .. })
        ));
        assert!(matches!(
            FormatVersion::of(
                &json!({"Format": "NeeView.Bookmark/46.3.0"}),
                &["NeeView.History"]
            ),
            Err(FormatError::UnexpectedName { .. })
        ));
    }
}
