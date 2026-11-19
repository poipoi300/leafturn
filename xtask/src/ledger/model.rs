//! The parity row and its TOML form, as `ledger/README.md` defines them.

use std::fmt::Write as _;

use serde::Deserialize;

/// Platform lanes a row can apply to, in ledger order.
pub const PLATFORMS: [&str; 4] = ["wayland", "x11", "macos", "windows"];

/// Parity tier of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
pub enum Tier {
    /// The reading core.
    P0,
    /// What a weekly user touches.
    P1,
    /// The long tail.
    P2,
    /// Windows-coupled or superseded.
    P3,
}

impl Tier {
    /// The tier as written in the ledger.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::P0 => "P0",
            Self::P1 => "P1",
            Self::P2 => "P2",
            Self::P3 => "P3",
        }
    }
}

/// The measured outcomes of a row.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    /// The command, setting or file is accepted by its entry point.
    pub input_accepted: bool,
    /// A test demonstrates the expected result.
    pub behaviour_matches: bool,
    /// Lanes with a passing, inspectable run.
    pub verified_on_platform: Vec<String>,
    /// Milestone by which a P0 or P1 row without tests must have one.
    pub pending: Option<String>,
}

/// One observable upstream behaviour.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    /// Stable ID in its upstream namespace.
    pub id: String,
    /// Upstream path relative to the reference checkout.
    pub source: String,
    /// Parity tier.
    pub tier: Tier,
    /// The one workspace crate that owns the acceptance result.
    pub owner: String,
    /// Lanes the row applies to.
    pub platforms: Vec<String>,
    /// Observable result.
    pub expected: String,
    /// Test or replay IDs that demonstrate the expectation.
    pub tests: Vec<String>,
    /// Named upstream values.
    pub defaults: toml::Table,
    /// Measured outcomes.
    pub status: Status,
}

/// A checked-in ledger file.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ledger {
    /// Rows in file order.
    pub rows: Vec<Row>,
}

/// Renders rows under `header`, whose lines become TOML comments.
pub fn render(header: &str, rows: &[Row]) -> String {
    let mut out = String::new();
    for line in header.lines() {
        out.push_str(if line.is_empty() { "#" } else { "# " });
        out.push_str(line);
        out.push('\n');
    }
    for row in rows {
        out.push_str("\n[[rows]]\n");
        let strings = |values: &[String]| {
            toml::Value::Array(values.iter().cloned().map(toml::Value::String).collect())
        };
        let fields = [
            ("id", toml::Value::String(row.id.clone())),
            ("source", toml::Value::String(row.source.clone())),
            ("tier", toml::Value::String(row.tier.as_str().to_owned())),
            ("owner", toml::Value::String(row.owner.clone())),
            ("platforms", strings(&row.platforms)),
            ("expected", toml::Value::String(row.expected.clone())),
            ("tests", strings(&row.tests)),
        ];
        for (key, value) in fields {
            let _ = writeln!(out, "{key} = {}", inline(&value));
        }
        out.push_str("\n[rows.defaults]\n");
        for (key, value) in &row.defaults {
            let _ = writeln!(out, "{} = {}", inline_key(key), inline(value));
        }
        out.push_str("\n[rows.status]\n");
        let _ = writeln!(out, "input_accepted = {}", row.status.input_accepted);
        let _ = writeln!(out, "behaviour_matches = {}", row.status.behaviour_matches);
        let _ = writeln!(
            out,
            "verified_on_platform = {}",
            inline(&strings(&row.status.verified_on_platform))
        );
        if let Some(pending) = &row.status.pending {
            let _ = writeln!(
                out,
                "pending = {}",
                inline(&toml::Value::String(pending.clone()))
            );
        }
    }
    out
}

fn inline_key(key: &str) -> String {
    let bare = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if bare {
        key.to_owned()
    } else {
        inline(&toml::Value::String(key.to_owned()))
    }
}

/// A TOML value on one line.
fn inline(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => {
            let mut out = String::from("\"");
            for c in text.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if c.is_control() => {
                        let _ = write!(out, "\\u{:04X}", u32::from(c));
                    }
                    c => out.push(c),
                }
            }
            out.push('"');
            out
        }
        toml::Value::Float(number) if number.is_finite() => format!("{number:?}"),
        toml::Value::Array(items) => format!(
            "[{}]",
            items.iter().map(inline).collect::<Vec<_>>().join(", ")
        ),
        toml::Value::Table(table) => {
            let entries: Vec<String> = table
                .iter()
                .map(|(key, item)| format!("{} = {}", inline_key(key), inline(item)))
                .collect();
            if entries.is_empty() {
                "{}".to_owned()
            } else {
                format!("{{ {} }}", entries.join(", "))
            }
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn row(id: &str, tier: Tier) -> Row {
        Row {
            id: id.to_owned(),
            source: "NeeView/A.cs".to_owned(),
            tier,
            owner: "lt-core".to_owned(),
            platforms: PLATFORMS.map(str::to_owned).to_vec(),
            expected: "Does a thing.".to_owned(),
            tests: Vec::new(),
            defaults: toml::Table::new(),
            status: Status::default(),
        }
    }

    #[test]
    fn rendered_rows_parse_back_to_the_same_values() {
        let mut first = row("cmd.Next", Tier::P0);
        first.expected = "Quote \" slash \\ tab\t line\n bell \u{7} done".to_owned();
        first.status.pending = Some("phase-1".to_owned());
        first
            .defaults
            .insert("shortcut".to_owned(), "Left,LeftClick".into());
        first
            .defaults
            .insert("odd key".to_owned(), toml::Value::Float(1.0));
        first
            .defaults
            .insert("count".to_owned(), toml::Value::Integer(-3));
        first
            .defaults
            .insert("flag".to_owned(), toml::Value::Boolean(true));
        first.defaults.insert(
            "list".to_owned(),
            toml::Value::Array(vec![1.into(), 2.into()]),
        );
        let mut nested = toml::Table::new();
        nested.insert("IsReverse".to_owned(), true.into());
        first
            .defaults
            .insert("parameter_defaults".to_owned(), nested.into());
        first
            .defaults
            .insert("empty".to_owned(), toml::Table::new().into());
        let mut second = row("cfg.A.B", Tier::P2);
        second.tests = vec!["test:lt-core::t".to_owned()];
        second.status.verified_on_platform = vec!["x11".to_owned()];
        let rows = vec![first, second];

        let text = render("Generated.\n\nMIT.", &rows);
        assert!(
            text.starts_with("# Generated.\n#\n# MIT.\n\n[[rows]]\nid = \"cmd.Next\"\n"),
            "{text}"
        );
        assert!(text.contains("\"odd key\" = 1.0\n") && text.contains("pending = \"phase-1\"\n"));
        let parsed: Ledger = toml::from_str(&text).unwrap();
        assert_eq!(parsed.rows, rows);
    }

    #[test]
    fn unknown_fields_and_tiers_do_not_parse() {
        let text = render("", &[row("a", Tier::P3)]);
        assert!(toml::from_str::<Ledger>(&text.replace("tier = \"P3\"", "tier = \"P9\"")).is_err());
        assert!(
            toml::from_str::<Ledger>(&text.replace("tests = []", "tests = []\nextra = 1")).is_err()
        );
        assert!(toml::from_str::<Ledger>(&text.replace("input_accepted = false\n", "")).is_err());
    }
}
