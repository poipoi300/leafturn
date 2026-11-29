//! Bounded, display-safe guidance from the standalone NeeView script analyzer.

use lt_script::nvjs_report::Report;
use lt_script::{Grant, MAX_SOURCE_BYTES, Trigger};
use serde::Serialize;

use super::report::display_text;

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
    pub(super) fn new(path: String, source: &str) -> Self {
        let analysis_omitted = (source.len() > MAX_SOURCE_BYTES).then(|| {
            format!(
                "decoded script is too large ({} bytes, limit {MAX_SOURCE_BYTES})",
                source.len()
            )
        });
        let analyzed = analysis_omitted.is_none();
        let report = Report::for_import(path, if analyzed { source } else { "" });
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
