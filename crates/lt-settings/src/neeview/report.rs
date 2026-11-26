//! What a dry run found: counts, values that have no place to go, conflicts
//! and locations that do not resolve on this machine.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;

/// Unmapped values a report lists one by one; any further ones are only
/// counted. A save file lists far fewer in practice, while a hostile one can
/// hold a value for every two bytes it has.
pub const LISTED_UNMAPPED: usize = 10_000;
/// Bytes of a listed value's file, path or JSON text that are kept; a longer
/// one is cut at a character boundary and ends in `…`.
pub const LISTED_TEXT_BYTES: usize = 256;

/// Why a value from a save file is not carried into the staged import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// NeeView 46.3 has no property of this name here.
    UnknownKey,
    /// Not a member of the property's enumeration. Upstream silently reads
    /// such a value as the enumeration's first member, named here.
    UnknownEnumValue {
        /// The member upstream would use.
        fallback: String,
    },
    /// The JSON value has the wrong type for the property. NeeView cannot
    /// deserialise a file that holds one.
    WrongType {
        /// What the property holds.
        expected: &'static str,
    },
    /// Null for a string, object or collection that NeeView does not declare
    /// nullable. NeeView reads the file; the value is not staged.
    NullReference,
    /// An obsolete property that 46.3 itself neither reads nor writes.
    IgnoredByUpstream,
    /// A pre-46.3 construct whose conversion this importer does not implement.
    LegacyNotMigrated,
    /// No built-in command, clone source or script of this name exists.
    UnknownCommand,
    /// A command parameter of a type the command does not take.
    ParameterMismatch,
    /// The command shares another command's parameter; upstream ignores its own.
    SharedParameter,
    /// A date without a UTC offset names no instant.
    NoUtcOffset,
    /// A tree node or list entry without a target.
    EmptyTarget,
    /// Understood, but this importer stages no record for it yet.
    NotStaged,
}

impl fmt::Display for Why {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKey => formatter.write_str("not a NeeView 46.3 property"),
            Self::UnknownEnumValue { fallback } => {
                write!(
                    formatter,
                    "not a member of the enumeration; NeeView reads it as {fallback}"
                )
            }
            Self::WrongType { expected } => write!(formatter, "expected {expected}"),
            Self::NullReference => formatter.write_str("null where NeeView declares none"),
            Self::IgnoredByUpstream => formatter.write_str("obsolete; NeeView 46.3 ignores it"),
            Self::LegacyNotMigrated => {
                formatter.write_str("legacy construct, conversion not implemented")
            }
            Self::UnknownCommand => formatter.write_str("no such command, clone source or script"),
            Self::ParameterMismatch => {
                formatter.write_str("parameter type does not belong to the command")
            }
            Self::SharedParameter => {
                formatter.write_str("command shares another command's parameter")
            }
            Self::NoUtcOffset => formatter.write_str("date has no UTC offset"),
            Self::EmptyTarget => formatter.write_str("entry has no target"),
            Self::NotStaged => formatter.write_str("recognised, not staged by this importer yet"),
        }
    }
}

/// A value left out of the staged import.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unmapped {
    /// Save file the value came from.
    pub file: String,
    /// Where in the file: a property path or record identity.
    pub at: String,
    /// The value, as JSON text.
    pub value: String,
    /// Why it was left out.
    pub why: Why,
}

/// Two sources that disagree about one thing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// Save file, or files, involved.
    pub file: String,
    /// What they disagree about.
    pub at: String,
    /// The values, and which one the import keeps.
    pub detail: String,
}

/// One save file that was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSummary {
    /// Name inside the profile.
    pub name: String,
    /// Its `Format` stamp.
    pub format: String,
    /// The file needed the relaxed JSON reader.
    pub hand_edited: bool,
}

/// The result of a dry run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Files read, in reading order.
    pub files: Vec<FileSummary>,
    /// Staged records per kind.
    pub counts: BTreeMap<&'static str, usize>,
    /// Values left out, the first [`LISTED_UNMAPPED`] of them.
    pub unmapped: Vec<Unmapped>,
    /// Values left out past those listed.
    pub unmapped_not_listed: usize,
    /// Disagreements inside the source.
    pub conflicts: Vec<Conflict>,
    /// Drives and shares no mapping rule covers, with the number of locations on each.
    pub unresolved_roots: BTreeMap<String, usize>,
    /// Locations that are not absolute Windows paths and cannot be mapped at all.
    pub unresolvable: Vec<String>,
    /// Mapped locations a probe did not find on disk.
    pub missing: Vec<String>,
    /// Facts worth a line that are neither losses nor conflicts.
    pub notes: Vec<String>,
    /// Files with a value of the wrong type, whether listed or not.
    mistyped: BTreeSet<String>,
}

impl Report {
    pub(crate) fn count(&mut self, kind: &'static str, amount: usize) {
        *self.counts.entry(kind).or_default() += amount;
    }

    pub(crate) fn unmapped(
        &mut self,
        file: &str,
        at: impl Into<String>,
        value: &serde_json::Value,
        why: Why,
    ) {
        if matches!(why, Why::WrongType { .. }) && !self.mistyped.contains(file) {
            self.mistyped.insert(file.to_owned());
        }
        if self.unmapped.len() == LISTED_UNMAPPED {
            self.unmapped_not_listed += 1;
            return;
        }
        // The value is written only up to the bytes kept, however large.
        let mut text = Clipped(Vec::new());
        let _ = serde_json::to_writer(&mut text, value);
        self.unmapped.push(Unmapped {
            file: clip(file),
            at: clip(&at.into()),
            value: clip_bytes(&text.0),
            why,
        });
    }

    /// Whether `file` held a value of the wrong type.
    pub(crate) fn mistyped(&self, file: &str) -> bool {
        self.mistyped.contains(file)
    }

    /// Keeps the unmapped values that `read`, which began as a copy of this
    /// report, added, and drops the rest of what it gathered.
    pub(crate) fn keep_unmapped_of(&mut self, mut read: Self) {
        let kept = self.unmapped.len();
        self.unmapped.extend(read.unmapped.drain(kept..));
        self.unmapped_not_listed = read.unmapped_not_listed;
        self.mistyped = read.mistyped;
    }

    pub(crate) fn conflict(
        &mut self,
        file: &str,
        at: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.conflicts.push(Conflict {
            file: file.to_owned(),
            at: at.into(),
            detail: detail.into(),
        });
    }
}

/// Collects up to one byte past [`LISTED_TEXT_BYTES`], then refuses more, which
/// stops the serialiser.
struct Clipped(Vec<u8>);

impl io::Write for Clipped {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let room = LISTED_TEXT_BYTES + 1 - self.0.len();
        if room == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        let taken = bytes.len().min(room);
        self.0.extend_from_slice(&bytes[..taken]);
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn clip(text: &str) -> String {
    clip_bytes(text.as_bytes())
}

/// The UTF-8 text of `bytes`, cut to [`LISTED_TEXT_BYTES`] with `…` added
/// when anything was left out.
fn clip_bytes(bytes: &[u8]) -> String {
    let cut = bytes.len() > LISTED_TEXT_BYTES;
    let kept = &bytes[..bytes.len().min(LISTED_TEXT_BYTES)];
    // Only a cut can end inside a character.
    let valid = match std::str::from_utf8(kept) {
        Ok(text) => text,
        Err(error) => std::str::from_utf8(&kept[..error.valid_up_to()]).expect("valid up to here"),
    };
    if cut {
        format!("{valid}…")
    } else {
        valid.to_owned()
    }
}

impl fmt::Display for Report {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(formatter, "Files read: {}", self.files.len())?;
        for file in &self.files {
            let edited = if file.hand_edited {
                " (hand-edited JSON)"
            } else {
                ""
            };
            writeln!(formatter, "  {}: {}{edited}", file.name, file.format)?;
        }
        writeln!(formatter, "Staged records:")?;
        for (kind, amount) in &self.counts {
            writeln!(formatter, "  {kind}: {amount}")?;
        }
        writeln!(
            formatter,
            "Unmapped values: {}",
            self.unmapped.len() + self.unmapped_not_listed
        )?;
        for unmapped in &self.unmapped {
            writeln!(
                formatter,
                "  {} {} = {}: {}",
                unmapped.file, unmapped.at, unmapped.value, unmapped.why
            )?;
        }
        if self.unmapped_not_listed > 0 {
            writeln!(
                formatter,
                "  … {} more not listed",
                self.unmapped_not_listed
            )?;
        }
        writeln!(formatter, "Conflicts: {}", self.conflicts.len())?;
        for conflict in &self.conflicts {
            writeln!(
                formatter,
                "  {} {}: {}",
                conflict.file, conflict.at, conflict.detail
            )?;
        }
        writeln!(
            formatter,
            "Unresolved Windows roots: {}",
            self.unresolved_roots.len()
        )?;
        for (root, amount) in &self.unresolved_roots {
            writeln!(
                formatter,
                "  {root} (locations: {amount}); add a mapping `{root}=<native path>`"
            )?;
        }
        writeln!(
            formatter,
            "Unresolvable locations: {}",
            self.unresolvable.len()
        )?;
        for location in &self.unresolvable {
            writeln!(formatter, "  {location}")?;
        }
        writeln!(formatter, "Mapped but not found: {}", self.missing.len())?;
        for location in &self.missing {
            writeln!(formatter, "  {location}")?;
        }
        for note in &self.notes {
            writeln!(formatter, "Note: {note}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    const OBJECT: Why = Why::WrongType {
        expected: "an object",
    };

    #[test]
    fn a_flood_of_unmapped_values_is_listed_in_part_and_counted_whole() {
        let mut report = Report::default();
        for index in 0..LISTED_UNMAPPED + 5 {
            report.unmapped(
                "History.json",
                format!("Items[{index}]"),
                &Value::from(0),
                OBJECT,
            );
        }
        // Past the listed values, a wrong type still counts.
        report.unmapped("UserSetting.json", "Config", &Value::from(1), OBJECT);
        assert_eq!(report.unmapped.len(), LISTED_UNMAPPED);
        assert_eq!(report.unmapped_not_listed, 6);
        assert!(report.mistyped("UserSetting.json") && report.mistyped("History.json"));
        assert!(!report.mistyped("Bookmark.json"));
        let text = report.to_string();
        assert!(text.contains(&format!("Unmapped values: {}\n", LISTED_UNMAPPED + 6)));
        assert!(text.contains("  … 6 more not listed\n"));
        assert!(!Report::default().to_string().contains("not listed"));
    }

    #[test]
    fn long_text_is_cut_at_a_character_boundary() {
        let mut report = Report::default();
        let long = "é".repeat(LISTED_TEXT_BYTES);
        report.unmapped(
            &long,
            long.clone(),
            &Value::from(long.clone()),
            Why::UnknownKey,
        );
        report.unmapped("f", "a", &Value::from("short"), Why::UnknownKey);
        let [cut, whole] = &report.unmapped[..] else {
            panic!("two values")
        };
        assert_eq!(cut.file, format!("{}…", "é".repeat(LISTED_TEXT_BYTES / 2)));
        assert_eq!(cut.at, cut.file);
        // After the opening quote, the cut falls inside a character.
        let kept = "é".repeat((LISTED_TEXT_BYTES - 1) / 2);
        assert_eq!(cut.value, format!("\"{kept}…"));
        assert_eq!(whole.value, "\"short\"");
    }

    #[test]
    fn a_dropped_reading_keeps_only_what_it_left_out() {
        let mut report = Report::default();
        report.unmapped("History.json", "Items[0]", &Value::Null, Why::EmptyTarget);
        let mut read = report.clone();
        read.count("settings", 3);
        read.unmapped("UserSetting.json", "Config", &Value::from(1), OBJECT);
        report.keep_unmapped_of(read);
        assert_eq!(report.unmapped.len(), 2);
        assert!(report.counts.is_empty() && report.mistyped("UserSetting.json"));
    }

    #[test]
    fn every_reason_reads_as_a_sentence_fragment() {
        let reasons = [
            (Why::UnknownKey, "not a NeeView 46.3 property"),
            (
                Why::UnknownEnumValue {
                    fallback: "FileName".into(),
                },
                "not a member of the enumeration; NeeView reads it as FileName",
            ),
            (
                Why::WrongType {
                    expected: "a number",
                },
                "expected a number",
            ),
            (Why::IgnoredByUpstream, "obsolete; NeeView 46.3 ignores it"),
            (
                Why::LegacyNotMigrated,
                "legacy construct, conversion not implemented",
            ),
            (
                Why::UnknownCommand,
                "no such command, clone source or script",
            ),
            (
                Why::ParameterMismatch,
                "parameter type does not belong to the command",
            ),
            (
                Why::SharedParameter,
                "command shares another command's parameter",
            ),
            (Why::NoUtcOffset, "date has no UTC offset"),
            (Why::EmptyTarget, "entry has no target"),
            (
                Why::NotStaged,
                "recognised, not staged by this importer yet",
            ),
        ];
        for (why, text) in reasons {
            assert_eq!(why.to_string(), text);
        }
    }
}
