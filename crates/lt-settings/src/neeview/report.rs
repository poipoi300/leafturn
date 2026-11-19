//! What a dry run found: counts, values that have no place to go, conflicts
//! and locations that do not resolve on this machine.

use std::collections::BTreeMap;
use std::fmt;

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
    /// Values left out.
    pub unmapped: Vec<Unmapped>,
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
        self.unmapped.push(Unmapped {
            file: file.to_owned(),
            at: at.into(),
            value: value.to_string(),
            why,
        });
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
        writeln!(formatter, "Unmapped values: {}", self.unmapped.len())?;
        for unmapped in &self.unmapped {
            writeln!(
                formatter,
                "  {} {} = {}: {}",
                unmapped.file, unmapped.at, unmapped.value, unmapped.why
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
    use super::*;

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
