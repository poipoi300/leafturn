//! What every plugin front end shows: the plugin manager window, `lt-app
//! plugins` and the reader's banner word a review and a running plugin the
//! same way, and none of them prints a plugin's own text as it is.

use super::load::Isolation;
use super::manager::{Activation, PluginStatus, Problem};
use super::manifest::PluginKind;
use super::trust::TrustLevel;

/// `text` with every character that could rewrite or hide what is around it
/// on a terminal or in a label written as an escape: control characters,
/// bidirectional controls and invisible formatting characters.
#[must_use]
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|character| {
            let hidden = character.is_control()
                || matches!(
                    character,
                    '\u{00ad}'
                        | '\u{061c}'
                        | '\u{180e}'
                        | '\u{200b}'..='\u{200f}'
                        | '\u{2028}'..='\u{202e}'
                        | '\u{2060}'..='\u{206f}'
                        | '\u{feff}'
                        | '\u{fff9}'..='\u{fffb}'
                );
            if hidden {
                format!("\\u{{{:x}}}", u32::from(character))
            } else {
                character.to_string()
            }
        })
        .collect()
}

/// The persistent banner while unsigned plugins run, from each one's name,
/// ID, the trust level of the payload that runs and where it runs. The ID
/// is always shown, since the name is the plugin's own text, and so is each
/// plugin that runs inside Leafturn rather than in a confined worker. `None`
/// while none runs.
#[must_use]
pub fn banner<'a>(
    running: impl IntoIterator<Item = (&'a str, &'a str, TrustLevel, Isolation)>,
) -> Option<String> {
    let unsigned: Vec<String> = running
        .into_iter()
        .filter(|(_, _, trust, _)| trust.shows_banner())
        .map(|(name, id, trust, isolation)| {
            let place = match isolation {
                Isolation::Worker => "",
                Isolation::InProcess => ", inside Leafturn",
            };
            format!("{} ({id}, {}{place})", printable(name), trust.label())
        })
        .collect();
    (!unsigned.is_empty()).then(|| format!("Unsigned plugins are running: {}", unsigned.join(", ")))
}

impl Activation {
    /// Whether the provider runs, as a list or a review says it.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::Disabled => "Off",
            Self::Enabled => "On",
            Self::Pending(pending) if pending.keeps_running => {
                "Update waiting for review; the approved version runs"
            }
            Self::Pending(_) => "Update waiting for review; nothing runs",
            Self::Blocked => "Blocked",
        }
    }
}

impl PluginStatus {
    /// The review's facts, label then text, in page order. Text that comes
    /// from the plugin's files is made [`printable`].
    #[must_use]
    pub fn facts(&self) -> Vec<(&'static str, String)> {
        let mut facts = vec![
            ("Provider ID", self.id.clone()),
            ("Version", printable(&self.version)),
            ("Trust", self.trust.label().to_owned()),
        ];
        let Some(plugin) = &self.plugin else {
            facts.push(("Source", "Built into Leafturn".to_owned()));
            return facts;
        };
        let rejected = plugin.problems.iter().any(|problem| {
            matches!(
                problem,
                Problem::BadSignature(_) | Problem::UnpinnedSignedPayload
            )
        });
        facts.push((
            "Signature",
            match (&plugin.signer, plugin.foreign_signature) {
                _ if rejected => "Present but rejected".to_owned(),
                (Some(signer), _) => format!("Signed by {}", printable(signer)),
                (None, true) => "Signed by a key you have not trusted".to_owned(),
                (None, false) => "None".to_owned(),
            },
        ));
        let kind = match plugin.kind {
            PluginKind::Wasm => "Wasm component",
            PluginKind::Native => "native worker",
        };
        facts.push(("Payload", format!("{kind}, {} bytes", plugin.payload_bytes)));
        facts.push(("SHA-256", plugin.hash.to_string()));
        facts.push(("License", printable(&plugin.license)));
        if !plugin.authors.is_empty() {
            facts.push(("Authors", printable(&plugin.authors.join(", "))));
        }
        if let Some(homepage) = &plugin.homepage {
            facts.push(("Homepage", printable(homepage)));
        }
        facts.push((
            "Folder",
            format!(
                "{} ({})",
                printable(&plugin.dir.display().to_string()),
                plugin.root.label()
            ),
        ));
        facts
    }

    /// For an update waiting for review: what changed since approval and
    /// what runs meanwhile. Empty otherwise.
    #[must_use]
    pub fn pending_lines(&self) -> Vec<String> {
        let (Activation::Pending(pending), Some(plugin)) = (&self.activation, &self.plugin) else {
            return Vec::new();
        };
        let mut lines = Vec::new();
        if pending.approved_trust != self.trust {
            lines.push(format!(
                "Approved as {}; the update is {}",
                pending.approved_trust.label(),
                self.trust.label()
            ));
        }
        if pending.payload_changed {
            lines.push(format!(
                "New payload: SHA-256 {}, replacing the approved {}",
                plugin.hash, pending.approved
            ));
        }
        lines.extend(pending.added.describe());
        lines.push(if pending.keeps_running {
            "Until you accept it, the approved version keeps running with what you approved"
                .to_owned()
        } else {
            "The approved version is gone or cannot run here, so nothing runs until you accept the update"
                .to_owned()
        });
        lines
    }

    /// Why it cannot be enabled, one [`printable`] line per problem.
    #[must_use]
    pub fn problem_lines(&self) -> Vec<String> {
        self.plugin
            .iter()
            .flat_map(|plugin| &plugin.problems)
            .map(|problem| printable(&problem.describe()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_characters_are_written_as_escapes() {
        assert_eq!(printable("Netpbm images"), "Netpbm images");
        assert_eq!(printable("ünïcode ✓"), "ünïcode ✓");
        assert_eq!(
            printable("a\u{1b}[2Ab\nc\u{202e}d\u{200b}e\u{feff}"),
            "a\\u{1b}[2Ab\\u{a}c\\u{202e}d\\u{200b}e\\u{feff}"
        );
    }

    #[test]
    fn the_banner_names_unsigned_plugins_by_id_and_level() {
        assert_eq!(
            banner([(
                "Signed",
                "org.example.s",
                TrustLevel::Signed,
                Isolation::Worker
            )]),
            None
        );
        assert_eq!(
            banner([
                (
                    "PNG\u{202e}",
                    "org.example.a",
                    TrustLevel::UserWasm,
                    Isolation::Worker
                ),
                (
                    "Signed",
                    "org.example.s",
                    TrustLevel::Signed,
                    Isolation::Worker
                ),
                (
                    "Fast",
                    "org.example.n",
                    TrustLevel::UserNative,
                    Isolation::Worker
                ),
            ])
            .as_deref(),
            Some(
                "Unsigned plugins are running: PNG\\u{202e} (org.example.a, Unsigned Wasm), \
                 Fast (org.example.n, Unsigned native)"
            )
        );
    }

    #[test]
    fn the_banner_says_when_a_plugin_runs_inside_leafturn() {
        assert_eq!(
            banner([(
                "Signed",
                "org.example.s",
                TrustLevel::Signed,
                Isolation::InProcess
            )]),
            None,
            "signed plugins show no banner wherever they run"
        );
        assert_eq!(
            banner([
                (
                    "Netpbm",
                    "org.example.a",
                    TrustLevel::UserWasm,
                    Isolation::InProcess
                ),
                (
                    "Other",
                    "org.example.b",
                    TrustLevel::UserWasm,
                    Isolation::Worker
                ),
            ])
            .as_deref(),
            Some(
                "Unsigned plugins are running: Netpbm (org.example.a, Unsigned Wasm, inside \
                 Leafturn), Other (org.example.b, Unsigned Wasm)"
            )
        );
    }

    #[test]
    fn activation_labels_say_what_runs() {
        assert_eq!(Activation::Disabled.label(), "Off");
        assert_eq!(Activation::Enabled.label(), "On");
        assert_eq!(Activation::Blocked.label(), "Blocked");
    }
}
