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

use serde::{Serialize, Serializer};

pub use super::script_guidance::ScriptGuidance;

/// Why a value from a save file is not carried into the staged import.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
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
    /// The value cannot be represented as a valid native setting or record.
    InvalidValue {
        /// The valid values for this field.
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
            Self::WrongType { expected } | Self::InvalidValue { expected } => {
                write!(formatter, "expected {expected}")
            }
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
        }
    }
}

/// Category of a recognized item the importer explicitly declined to import.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum DeclineCategory {
    /// Windows-only integration or platform setting (task tray, ClearType, Aero snap, 7-Zip DLL paths).
    WindowsOnly,
    /// Susie image or archive plugin configuration or binary.
    Susie,
    /// Windows Imaging Component (WIC) setting.
    Wic,
    /// Disposable thumbnail cache database or executable plugin binary.
    CacheOrBinary,
    /// Recognized NeeView feature that Leafturn intentionally does not import.
    UnsupportedFeature,
}

impl fmt::Display for DeclineCategory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WindowsOnly => formatter.write_str("Windows-only"),
            Self::Susie => formatter.write_str("Susie plugin"),
            Self::Wic => formatter.write_str("WIC"),
            Self::CacheOrBinary => formatter.write_str("cache/binary"),
            Self::UnsupportedFeature => formatter.write_str("unsupported feature"),
        }
    }
}

/// A recognized setting, section or artifact explicitly declined during import.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Declined {
    /// Save file or profile path where the item appeared.
    pub file: String,
    /// Property path, top-level section name, or artifact path.
    pub at: String,
    /// Why this category is declined.
    pub category: DeclineCategory,
    /// Human-readable explanation.
    pub reason: String,
}

/// A value left out of the staged import.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Conflict {
    /// Save file, or files, involved.
    pub file: String,
    /// What they disagree about.
    pub at: String,
    /// The values, and which one the import keeps.
    pub detail: String,
}

/// One save file that was read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FileSummary {
    /// Name inside the profile.
    pub name: String,
    /// Its `Format` stamp.
    pub format: String,
    /// The file needed the relaxed JSON reader.
    pub hand_edited: bool,
}

/// The result of a dry run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Files read, in reading order.
    pub files: Vec<FileSummary>,
    /// Additional files beyond the listing limit.
    pub files_not_listed: usize,
    /// Staged records per kind.
    pub counts: BTreeMap<&'static str, usize>,
    /// Recognized settings, sections and artifacts explicitly declined.
    pub declined: Vec<Declined>,
    /// Additional declined beyond the listing limit.
    pub declined_not_listed: usize,
    /// Porting guidance for recognized legacy scripts, in source path order.
    pub legacy_scripts: Vec<ScriptGuidance>,
    /// Legacy scripts past the guidance listing limit.
    pub legacy_scripts_not_listed: usize,
    /// Values left out, the first [`LISTED_UNMAPPED`] of them.
    pub unmapped: Vec<Unmapped>,
    /// Values left out past those listed.
    pub unmapped_not_listed: usize,
    /// Disagreements inside the source.
    pub conflicts: Vec<Conflict>,
    /// Additional conflicts beyond the listing limit.
    pub conflicts_not_listed: usize,
    /// Drives and shares no mapping rule covers, with the number of locations on each.
    pub unresolved_roots: BTreeMap<String, usize>,
    /// Additional unresolved roots beyond the listing limit.
    pub unresolved_roots_not_listed: usize,
    /// Locations that are not absolute Windows paths and cannot be mapped at all.
    pub unresolvable: Vec<String>,
    /// Additional unresolvable beyond the listing limit.
    pub unresolvable_not_listed: usize,
    /// Mapped locations a probe did not find on disk.
    pub missing: Vec<String>,
    /// Additional missing beyond the listing limit.
    pub missing_not_listed: usize,
    /// Facts worth a line that are neither losses nor conflicts.
    pub notes: Vec<String>,
    /// Additional notes beyond the listing limit.
    pub notes_not_listed: usize,
    /// Files with a value of the wrong type, whether listed or not.
    #[serde(serialize_with = "display_file_names")]
    mistyped: BTreeSet<String>,
}

fn display_file_names<S: Serializer>(
    files: &BTreeSet<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(files.iter().map(|file| display_text(file)))
}

impl Report {
    pub(crate) fn count(&mut self, kind: &'static str, amount: usize) {
        *self.counts.entry(kind).or_default() += amount;
    }

    pub(crate) fn decline(
        &mut self,
        file: &str,
        at: impl Into<String>,
        category: DeclineCategory,
        reason: impl Into<String>,
    ) {
        if self.declined.len() >= LISTED_UNMAPPED {
            self.declined_not_listed += 1;
            return;
        }
        self.declined.push(Declined {
            file: display_text(file),
            at: display_text(&at.into()),
            category,
            reason: display_text(&reason.into()),
        });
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
            file: display_text(file),
            at: display_text(&at.into()),
            value: text.display_json(),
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
        if self.conflicts.len() >= LISTED_UNMAPPED {
            self.conflicts_not_listed += 1;
            return;
        }
        self.conflicts.push(Conflict {
            file: display_text(file),
            at: display_text(&at.into()),
            detail: display_text(&detail.into()),
        });
    }

    pub(crate) fn note(&mut self, text: String) {
        list_text(&mut self.notes, &mut self.notes_not_listed, &text);
    }

    pub(crate) fn missing_path(&mut self, text: String) {
        list_text(&mut self.missing, &mut self.missing_not_listed, &text);
    }

    pub(crate) fn unresolvable_path(&mut self, text: &str) {
        list_text(
            &mut self.unresolvable,
            &mut self.unresolvable_not_listed,
            text,
        );
    }

    pub(crate) fn unresolved_root(&mut self, root: &str) {
        let key = display_text(root);
        if self.unresolved_roots.len() < LISTED_UNMAPPED || self.unresolved_roots.contains_key(&key)
        {
            *self.unresolved_roots.entry(key).or_default() += 1;
        } else {
            self.unresolved_roots_not_listed += 1;
        }
    }
}

fn list_text(items: &mut Vec<String>, overflow: &mut usize, text: &str) {
    if items.len() < LISTED_UNMAPPED {
        items.push(display_text(text));
    } else {
        *overflow += 1;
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

impl Clipped {
    fn display_json(&self) -> String {
        let text = match std::str::from_utf8(&self.0) {
            Ok(text) => text,
            Err(error) => {
                std::str::from_utf8(&self.0[..error.valid_up_to()]).expect("valid up to here")
            }
        };
        let omitted = self.0.len() > LISTED_TEXT_BYTES;
        display_chars(text.chars().chain(omitted.then_some('…')), true)
    }
}

/// Caps an untrusted label and makes display controls visible in a single row.
pub(super) fn display_text(text: &str) -> String {
    display_chars(text.chars(), false)
}

fn display_chars(chars: impl Iterator<Item = char>, json: bool) -> String {
    let mut label = String::new();
    for ch in chars {
        if ch.is_control()
            || matches!(ch, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
        {
            // JSON already escapes the ASCII controls that require escaping.
            // Display controls in the remaining BMP range use JSON's spelling.
            let escape = if json {
                format!("\\u{:04x}", u32::from(ch))
            } else {
                ch.escape_debug().to_string()
            };
            if label.len() + escape.len() <= LISTED_TEXT_BYTES {
                label.push_str(&escape);
                continue;
            }
        } else if label.len() + ch.len_utf8() <= LISTED_TEXT_BYTES {
            label.push(ch);
            continue;
        }
        label.push('…');
        break;
    }
    label
}

impl fmt::Display for Report {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            formatter,
            "Files read: {}",
            self.files.len() + self.files_not_listed
        )?;
        for file in &self.files {
            let edited = if file.hand_edited {
                " (hand-edited JSON)"
            } else {
                ""
            };
            writeln!(formatter, "  {}: {}{edited}", file.name, file.format)?;
        }
        overflow(formatter, self.files_not_listed)?;
        writeln!(formatter, "Staged records:")?;
        for (kind, amount) in &self.counts {
            writeln!(formatter, "  {kind}: {amount}")?;
        }
        writeln!(
            formatter,
            "Explicitly declined: {}",
            self.declined.len() + self.declined_not_listed
        )?;
        for declined in &self.declined {
            writeln!(
                formatter,
                "  [{}] {} {}: {}",
                declined.category, declined.file, declined.at, declined.reason
            )?;
        }
        overflow(formatter, self.declined_not_listed)?;
        if !self.legacy_scripts.is_empty() {
            writeln!(formatter, "Legacy script porting guidance:")?;
            for script in &self.legacy_scripts {
                for line in script.lines(usize::MAX) {
                    writeln!(formatter, "  {line}")?;
                }
            }
            if self.legacy_scripts_not_listed > 0 {
                writeln!(
                    formatter,
                    "  {} scripts not listed",
                    self.legacy_scripts_not_listed
                )?;
            }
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
        writeln!(
            formatter,
            "Conflicts: {}",
            self.conflicts.len() + self.conflicts_not_listed
        )?;
        for conflict in &self.conflicts {
            writeln!(
                formatter,
                "  {} {}: {}",
                conflict.file, conflict.at, conflict.detail
            )?;
        }
        overflow(formatter, self.conflicts_not_listed)?;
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
        overflow(formatter, self.unresolved_roots_not_listed)?;
        writeln!(
            formatter,
            "Unresolvable locations: {}",
            self.unresolvable.len() + self.unresolvable_not_listed
        )?;
        for location in &self.unresolvable {
            writeln!(formatter, "  {location}")?;
        }
        overflow(formatter, self.unresolvable_not_listed)?;
        writeln!(
            formatter,
            "Mapped but not found: {}",
            self.missing.len() + self.missing_not_listed
        )?;
        for location in &self.missing {
            writeln!(formatter, "  {location}")?;
        }
        overflow(formatter, self.missing_not_listed)?;
        for note in &self.notes {
            writeln!(formatter, "Note: {note}")?;
        }
        overflow(formatter, self.notes_not_listed)?;
        Ok(())
    }
}

fn overflow(formatter: &mut fmt::Formatter<'_>, amount: usize) -> fmt::Result {
    if amount > 0 {
        writeln!(formatter, "  … {amount} more not listed")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    const OBJECT: Why = Why::WrongType {
        expected: "an object",
    };

    #[test]
    fn declines_keep_bounded_text_and_an_exact_item_count() {
        let mut report = Report::default();
        let label = "é".repeat(LISTED_TEXT_BYTES);
        report.decline(
            &label,
            label.clone(),
            DeclineCategory::UnsupportedFeature,
            label.clone(),
        );
        for _ in 0..LISTED_UNMAPPED {
            report.decline(
                "UserSetting.json",
                "Config.Field",
                DeclineCategory::UnsupportedFeature,
                "Unsupported field",
            );
        }
        let first = &report.declined[0];
        assert!(first.file.len() <= LISTED_TEXT_BYTES + "…".len());
        assert_eq!(first.file, first.at);
        assert_eq!(first.file, first.reason);
        assert_eq!(report.declined.len(), LISTED_UNMAPPED);
        assert_eq!(report.declined_not_listed, 1);
    }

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
    fn display_rows_escape_controls_without_changing_mistyped_detection() {
        let mut report = Report::default();
        let label = "Label\n\u{202e}";
        let value = Value::from(label);
        let expected = r"Label\n\u{202e}";
        report.decline(label, label, DeclineCategory::UnsupportedFeature, label);
        report.unmapped(label, label, &value, OBJECT);
        report.note(label.to_owned());
        report.missing_path(label.to_owned());
        report.unresolvable_path(label);
        report.unresolved_root(label);
        assert!(report.mistyped(label));
        assert!(!report.mistyped(expected));
        let decline = &report.declined[0];
        let unmapped = &report.unmapped[0];
        for displayed in [
            &decline.file,
            &decline.at,
            &decline.reason,
            &unmapped.file,
            &unmapped.at,
            &report.notes[0],
            &report.missing[0],
            &report.unresolvable[0],
            report.unresolved_roots.keys().next().unwrap(),
        ] {
            assert_eq!(displayed, expected);
        }
        assert_eq!(unmapped.value, r#""Label\n\u202e""#);
        assert_eq!(
            serde_json::from_str::<Value>(&unmapped.value).unwrap(),
            value
        );
        let text = report.to_string();
        assert!(!text.contains('\u{202e}'));
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains('\u{202e}'));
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
            (Why::NullReference, "null where NeeView declares none"),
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
        ];
        for (why, text) in reasons {
            assert_eq!(why.to_string(), text);
        }
    }

    #[test]
    fn decline_categories_and_report_display_are_readable() {
        let categories = [
            (DeclineCategory::WindowsOnly, "Windows-only"),
            (DeclineCategory::Susie, "Susie plugin"),
            (DeclineCategory::Wic, "WIC"),
            (DeclineCategory::CacheOrBinary, "cache/binary"),
            (DeclineCategory::UnsupportedFeature, "unsupported feature"),
        ];
        for (category, label) in categories {
            assert_eq!(category.to_string(), label);
        }
        let mut report = Report::default();
        report.decline(
            "UserSetting.json",
            "SusiePlugins",
            DeclineCategory::Susie,
            "Windows-only plugin",
        );
        let rendered = report.to_string();
        assert!(rendered.contains("Explicitly declined: 1"));
        assert!(
            rendered.contains("[Susie plugin] UserSetting.json SusiePlugins: Windows-only plugin")
        );
    }
}
