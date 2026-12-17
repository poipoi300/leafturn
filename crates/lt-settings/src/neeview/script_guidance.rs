//! Bounded, display-safe guidance from the standalone NeeView script
//! analyzer, with retired settings pointed at their successors in the schema.

use lt_script::nvjs_report::{self, Report};
use lt_script::{Grant, MAX_SOURCE_BYTES, Trigger};
use serde::Serialize;

use super::report::display_text;
use super::schema::{ConfigProperty, Kind, Schema};

// Sets both the number of reports kept and the total amount of text that can
// reach the tokenizer (at most 32 MiB). Profiles can hold 512 MiB of files.
pub(super) const LISTED_SCRIPTS: usize = 32;
const LISTED_FINDINGS: usize = 128;

/// Porting advice for one script in the source profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ScriptGuidance {
    path: String,
    trigger: ScriptTrigger,
    guide: &'static str,
    findings: Vec<Finding>,
    findings_not_listed: usize,
    grants: Vec<&'static str>,
    portable: Option<bool>,
    analysis_omitted: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
enum ScriptTrigger {
    Event(&'static str),
    Command(String),
    InvalidName,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Finding {
    line: usize,
    member: String,
    replacement: Option<String>,
    grant: Option<&'static str>,
    note: Option<String>,
}

impl ScriptGuidance {
    pub(super) fn new(path: String, source: &str, schema: &Schema) -> Self {
        let analysis_omitted = (source.len() > MAX_SOURCE_BYTES).then(|| {
            format!(
                "decoded script is too large ({} bytes, limit {MAX_SOURCE_BYTES})",
                source.len()
            )
        });
        let analyzed = analysis_omitted.is_none();
        let mut report = Report::for_import(path, if analyzed { source } else { "" });
        for finding in &mut report.findings {
            redirect_retired(finding, schema);
        }
        let needs_rename = report.needs_rename();
        let trigger = match &report.trigger {
            Trigger::Command(_) if needs_rename => ScriptTrigger::InvalidName,
            Trigger::Event(event) => ScriptTrigger::Event(event.stem()),
            Trigger::Command(stem) => ScriptTrigger::Command(display_text(&format!(
                "{}{}",
                super::commands::SCRIPT_PREFIX,
                stem
            ))),
        };
        let grants = report.grants().into_iter().map(Grant::name).collect();
        let portable = analyzed.then(|| !needs_rename && report.portable());
        let guide = if needs_rename {
            "Rename the Luau port with a valid script file name and update any bindings to use it."
        } else {
            report.guide()
        };
        let findings_not_listed = report.findings.len().saturating_sub(LISTED_FINDINGS);
        let findings = report
            .findings
            .into_iter()
            .take(LISTED_FINDINGS)
            .map(|finding| Finding {
                line: finding.line,
                member: display_text(&finding.member),
                replacement: finding.replacement.as_deref().map(display_text),
                note: finding.note.as_deref().map(display_text),
                grant: finding.grant.map(Grant::name),
            })
            .collect();
        Self {
            path: display_text(&report.path),
            trigger,
            guide,
            findings,
            findings_not_listed,
            grants,
            portable,
            analysis_omitted,
        }
    }

    /// Text rows shared by the CLI and wizard, with at most `finding_limit`
    /// findings. The omitted count includes findings past either limit.
    pub fn lines(&self, finding_limit: usize) -> Vec<String> {
        let trigger = match &self.trigger {
            ScriptTrigger::Event(event) => format!("run by the {event} event"),
            ScriptTrigger::Command(command) => format!("run by the {command} command"),
            ScriptTrigger::InvalidName => "rename needed".to_owned(),
        };
        let mut rows = vec![format!("{}: {trigger}", self.path)];
        if let Some(reason) = &self.analysis_omitted {
            rows.push(format!("Analysis omitted: {reason}"));
        } else if self.findings.is_empty() {
            rows.push("No NeeView script API uses found".to_owned());
        }
        if !self.grants.is_empty() {
            rows.push(format!("grants for a port: {}", self.grants.join(", ")));
        }
        if self.portable == Some(false) {
            rows.push("Needs a decision before a port behaves the same".to_owned());
        }
        let omitted = self.findings_not_listed + self.findings.len().saturating_sub(finding_limit);
        if omitted > 0 {
            rows.push(format!("{omitted} findings not listed"));
        }
        rows.push(self.guide.to_owned());
        rows.extend(self.findings.iter().take(finding_limit).map(|finding| {
            let replacement = finding.replacement.as_deref().unwrap_or("no replacement");
            let mut row = format!("line {}: {} -> {replacement}", finding.line, finding.member);
            if let Some(grant) = finding.grant {
                row.push_str(&format!(" [{grant}]"));
            }
            if let Some(note) = &finding.note {
                row.push_str(&format!(" ({note})"));
            }
            row
        }));
        rows
    }
}

/// Looks up `path` in `schema.config`, or its nearest known ancestor when
/// `path` names a member below a schema entry (such as a retired section or
/// effect unit).
fn find_config<'s, 'p>(
    schema: &'s Schema,
    path: &'p str,
) -> Option<(&'p str, Option<&'p str>, &'s ConfigProperty)> {
    if let Some(property) = schema.config.get(path) {
        return Some((path, None, property));
    }
    let mut prefix = path;
    while let Some((parent, _)) = prefix.rsplit_once('.') {
        if let Some(property) = schema.config.get(parent) {
            return Some((parent, Some(&path[parent.len() + 1..]), property));
        }
        prefix = parent;
    }
    None
}

/// Whether a retired setting and its successor accept the same kind of script
/// value.
fn same_value_kind(old: &ConfigProperty, new: &ConfigProperty) -> bool {
    match (old.value.kind, new.value.kind) {
        (Kind::Enum, Kind::Enum) => old.value.enumeration == new.value.enumeration,
        (Kind::Opaque, Kind::Opaque) | (Kind::Object, Kind::Object) => {
            old.type_name == new.type_name
        }
        // ThemeConfig exposes ThemeSource to scripts as its string name.
        (Kind::String, Kind::Opaque) if new.type_name == "ThemeSource" => true,
        (old_kind, new_kind) => old_kind == new_kind,
    }
}

/// Points a finding on a retired setting (or a member below a retired section
/// or effect unit) at the setting NeeView names in its place. NeeView raises
/// for most retired names or only forwards them, and Leafturn has none of
/// them. When NeeView names no single setting, or names a config section that
/// does not accept the access, the finding loses its replacement and grant
/// and says what NeeView suggests.
fn redirect_retired(finding: &mut nvjs_report::Finding, schema: &Schema) {
    let Some(path) = finding
        .replacement
        .as_deref()
        .and_then(|replacement| replacement.strip_prefix("nv.Config."))
    else {
        return;
    };
    let Some((matched, tail, property)) = find_config(schema, path) else {
        return;
    };
    let Some(retired) = &property.obsolete else {
        return;
    };
    let since = retired.since.map_or_else(
        || "obsolete".to_owned(),
        |major| format!("obsolete since NeeView {major}"),
    );
    let alternative = retired.alternative.as_deref();
    // NeeView names a sibling by its name and anything else by its script path.
    let resolved = alternative.and_then(|alternative| {
        let successor = match alternative.strip_prefix("nv.Config.") {
            Some(absolute) => absolute.to_owned(),
            None => matched.rsplit_once('.').map_or_else(
                || alternative.to_owned(),
                |(parents, _)| format!("{parents}.{alternative}"),
            ),
        };
        let setting = schema.config.get(&successor)?;
        Some((successor, setting))
    });
    let replacement = resolved.as_ref().and_then(|(successor, setting)| {
        let same_section = property.value.kind == Kind::Object
            && setting.value.kind == Kind::Object
            && setting.type_name == property.type_name;
        match tail {
            Some(tail) if same_section => {
                let child_path = format!("{successor}.{tail}");
                let child = schema.config.get(&child_path)?;
                let writable_or_read = child.value.kind != Kind::Object || finding.grant.is_none();
                (child.obsolete.is_none() && writable_or_read).then_some((child_path, true))
            }
            Some(_) => None,
            None => {
                // A config section does not accept value writes or replace a
                // non-object setting.
                if setting.value.kind == Kind::Object && (!same_section || finding.grant.is_some())
                {
                    return None;
                }
                Some((successor.clone(), same_value_kind(property, setting)))
            }
        }
    });
    let (next_replacement, note) = match replacement {
        Some((successor, same_kind)) => {
            let kind = if same_kind {
                ""
            } else {
                ", which takes another kind of value"
            };
            (
                Some(format!("nv.Config.{successor}")),
                format!("{since}; NeeView names this replacement{kind}"),
            )
        }
        None => {
            let note = match (&resolved, alternative) {
                (Some((successor, _)), _) => {
                    format!("{since}; NeeView suggests nv.Config.{successor}")
                }
                (None, Some(alternative)) => {
                    format!("{since}; NeeView suggests {alternative}")
                }
                (None, None) => format!("{since} with no replacement"),
            };
            (None, note)
        }
    };
    // The report notes a config finding only when it has no replacement.
    debug_assert!(finding.note.is_none(), "{finding:?}");
    if next_replacement.is_none() {
        finding.grant = None;
    }
    finding.replacement = next_replacement;
    finding.note = Some(note);
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::neeview::schema::{JsonAccess, ValueType};

    fn enum_property(enumeration: &str) -> ConfigProperty {
        ConfigProperty {
            path: "Section.Value".to_owned(),
            type_name: enumeration.to_owned(),
            value: ValueType {
                kind: Kind::Enum,
                enumeration: Some(enumeration.to_owned()),
                nullable: false,
                default: Value::Null,
            },
            json: JsonAccess::Rw,
            obsolete: None,
        }
    }

    #[test]
    fn enum_kind_comparison_distinguishes_different_enumerations() {
        let first = enum_property("PageEndAction");
        let same = enum_property("PageEndAction");
        let other = enum_property("FolderSortOrder");
        assert!(same_value_kind(&first, &same));
        assert!(!same_value_kind(&first, &other));
    }
}
