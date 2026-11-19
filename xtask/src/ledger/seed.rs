//! Hand-maintained tiers, owners and evidence, joined onto the extracted rows.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::model::{PLATFORMS, Row, Status, Tier};

/// A row as extracted, before the seed assigns its tier and owner.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    /// Stable row ID.
    pub id: String,
    /// Upstream path relative to the reference checkout.
    pub source: String,
    /// Generated observable result; a seed rule can replace or extend it.
    pub expected: String,
    /// Named upstream values.
    pub defaults: toml::Table,
    /// `CommandGroup` of a command row, for group rules.
    pub group: Option<String>,
}

/// Rows generated per member of an upstream enum.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnumRows {
    /// ID namespace, for example `mode`.
    pub namespace: String,
    /// Upstream enum name.
    #[serde(rename = "enum")]
    pub name: String,
    /// Whether IDs include the enum name: `mode.PageMode.SinglePage`.
    #[serde(default)]
    pub qualified: bool,
    /// Members that are not behaviours, such as `None`.
    #[serde(default)]
    pub skip: Vec<String>,
}

/// A row for a surface that no upstream declaration names on its own.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtraRow {
    /// Stable row ID.
    pub id: String,
    /// Upstream file that defines the surface; must exist in the reference tree.
    pub source: String,
    /// Observable result.
    pub expected: String,
    /// Named upstream values.
    #[serde(default)]
    pub defaults: toml::Table,
}

/// Fields a rule gives to the rows it selects. Exactly one selector must be set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// Selects exactly these rows. Every listed ID must exist.
    pub ids: Option<Vec<String>>,
    /// Selects rows whose ID starts with this text.
    pub prefix: Option<String>,
    /// Selects command rows of this `CommandGroup`.
    pub group: Option<String>,
    /// Parity tier.
    pub tier: Option<Tier>,
    /// Owning workspace crate.
    pub owner: Option<String>,
    /// Applicable lanes; all four when no rule sets them.
    pub platforms: Option<Vec<String>>,
    /// Replaces the generated observable result.
    pub expected: Option<String>,
    /// Appended to the observable result, for an equivalent or a decline.
    pub note: Option<String>,
    /// Test or replay IDs.
    pub tests: Option<Vec<String>>,
    /// Status flag.
    pub input_accepted: Option<bool>,
    /// Status flag.
    pub behaviour_matches: Option<bool>,
    /// Lanes with a passing run.
    pub verified_on_platform: Option<Vec<String>>,
}

/// The seed file.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seed {
    /// Milestone a row without tests is pending on, by tier.
    pub pending: BTreeMap<String, String>,
    /// Enums that become rows.
    #[serde(default)]
    pub enum_rows: Vec<EnumRows>,
    /// Hand-written rows.
    #[serde(default)]
    pub extra_rows: Vec<ExtraRow>,
    /// Rules, most general first by convention; precedence is by selector, not position.
    pub rules: Vec<Rule>,
}

/// A seed that cannot be applied.
#[derive(Debug, thiserror::Error)]
pub enum SeedError {
    /// The seed is not valid TOML of the expected shape.
    #[error("seed: {0}")]
    Parse(#[from] toml::de::Error),
    /// A rule has no selector or more than one.
    #[error("seed rule {0} needs exactly one of `ids`, `prefix` and `group`")]
    Selector(usize),
    /// A rule or listed ID selects no row.
    #[error("stale seed: {0} matches no row")]
    Stale(String),
    /// No rule gives a row its tier or owner.
    #[error("row `{id}` has no seed rule that sets `{field}`")]
    Unassigned {
        /// The row.
        id: String,
        /// `tier` or `owner`.
        field: &'static str,
    },
    /// Two equally specific rules disagree, which would give a row two owners or tiers.
    #[error("row `{id}`: equally specific seed rules set `{field}` to `{first}` and `{second}`")]
    Conflict {
        /// The row.
        id: String,
        /// `tier` or `owner`.
        field: &'static str,
        /// Value from the earlier rule.
        first: String,
        /// Value from the later rule.
        second: String,
    },
    /// Two drafts share an ID.
    #[error("duplicate row id `{0}`")]
    Duplicate(String),
    /// A P0 or P1 row has no tests and the seed names no milestone for its tier.
    #[error("seed `[pending]` names no milestone for tier {0}")]
    NoMilestone(&'static str),
}

/// How specifically a rule selects a row: exact ID, then command group, then longest prefix.
type Specificity = (u8, usize);

fn specificity(rule: &Rule, draft: &Draft) -> Option<Specificity> {
    if let Some(ids) = &rule.ids {
        return ids.contains(&draft.id).then_some((2, 0));
    }
    if let Some(prefix) = &rule.prefix {
        return draft
            .id
            .starts_with(prefix.as_str())
            .then_some((0, prefix.len()));
    }
    (rule.group.is_some() && rule.group == draft.group).then_some((1, 0))
}

impl Seed {
    /// Parses a seed file and checks that every rule has one selector.
    pub fn parse(text: &str) -> Result<Self, SeedError> {
        let seed: Self = toml::from_str(text)?;
        for (index, rule) in seed.rules.iter().enumerate() {
            let selectors = [
                rule.ids.is_some(),
                rule.prefix.is_some(),
                rule.group.is_some(),
            ];
            if selectors.into_iter().filter(|set| *set).count() != 1 {
                return Err(SeedError::Selector(index + 1));
            }
        }
        Ok(seed)
    }

    /// Joins the rules onto `drafts`, keeping draft order.
    ///
    /// Each field comes from the most specific rule that sets it. Every rule and
    /// every listed ID must select a row, and every row must end with a tier and
    /// an owner.
    pub fn apply(&self, drafts: Vec<Draft>) -> Result<Vec<Row>, SeedError> {
        let mut used = vec![false; self.rules.len()];
        let mut seen = BTreeMap::new();
        let mut rows = Vec::with_capacity(drafts.len());
        for draft in drafts {
            if seen.insert(draft.id.clone(), ()).is_some() {
                return Err(SeedError::Duplicate(draft.id));
            }
            let mut matching: Vec<(Specificity, &Rule)> = Vec::new();
            for (index, rule) in self.rules.iter().enumerate() {
                if let Some(rank) = specificity(rule, &draft) {
                    used[index] = true;
                    matching.push((rank, rule));
                }
            }
            matching.sort_by_key(|(rank, _)| *rank);
            rows.push(self.row(draft, &matching)?);
        }
        for (rule, used) in self.rules.iter().zip(used) {
            let listed = rule.ids.iter().flatten().find(|id| !seen.contains_key(*id));
            if let Some(id) = listed {
                return Err(SeedError::Stale(format!("id `{id}`")));
            }
            if !used {
                let selector = rule
                    .prefix
                    .as_ref()
                    .map(|prefix| format!("prefix `{prefix}`"));
                let selector =
                    selector.or(rule.group.as_ref().map(|group| format!("group `{group}`")));
                return Err(SeedError::Stale(
                    selector.unwrap_or_else(|| "a rule with empty `ids`".to_owned()),
                ));
            }
        }
        Ok(rows)
    }

    fn row(&self, draft: Draft, matching: &[(Specificity, &Rule)]) -> Result<Row, SeedError> {
        let mut tier: Option<(Specificity, Tier)> = None;
        let mut owner: Option<(Specificity, &String)> = None;
        let conflict = |field, first: &str, second: &str| SeedError::Conflict {
            id: draft.id.clone(),
            field,
            first: first.to_owned(),
            second: second.to_owned(),
        };
        for (rank, rule) in matching {
            if let Some(value) = rule.tier {
                match tier {
                    Some((earlier, first)) if earlier == *rank && first != value => {
                        return Err(conflict("tier", first.as_str(), value.as_str()));
                    }
                    _ => tier = Some((*rank, value)),
                }
            }
            if let Some(value) = &rule.owner {
                match owner {
                    Some((earlier, first)) if earlier == *rank && first != value => {
                        return Err(conflict("owner", first, value));
                    }
                    _ => owner = Some((*rank, value)),
                }
            }
        }
        let last = |field: fn(&Rule) -> Option<&Vec<String>>| {
            matching
                .iter()
                .rev()
                .find_map(|(_, rule)| field(rule))
                .cloned()
        };
        let flag = |field: fn(&Rule) -> Option<bool>| {
            matching
                .iter()
                .rev()
                .find_map(|(_, rule)| field(rule))
                .unwrap_or(false)
        };
        let (_, tier) = tier.ok_or_else(|| SeedError::Unassigned {
            id: draft.id.clone(),
            field: "tier",
        })?;
        let (_, owner) = owner.ok_or_else(|| SeedError::Unassigned {
            id: draft.id.clone(),
            field: "owner",
        })?;
        let tests = last(|rule| rule.tests.as_ref()).unwrap_or_default();
        let pending = match tier {
            Tier::P0 | Tier::P1 if tests.is_empty() => Some(
                self.pending
                    .get(tier.as_str())
                    .cloned()
                    .ok_or(SeedError::NoMilestone(tier.as_str()))?,
            ),
            _ => None,
        };
        let mut expected = matching
            .iter()
            .rev()
            .find_map(|(_, rule)| rule.expected.clone())
            .unwrap_or(draft.expected);
        if let Some(note) = matching
            .iter()
            .rev()
            .find_map(|(_, rule)| rule.note.as_ref())
        {
            expected = format!("{expected} {note}");
        }
        Ok(Row {
            id: draft.id,
            source: draft.source,
            tier,
            owner: owner.clone(),
            platforms: last(|rule| rule.platforms.as_ref())
                .unwrap_or_else(|| PLATFORMS.map(str::to_owned).to_vec()),
            expected,
            tests,
            defaults: draft.defaults,
            status: Status {
                input_accepted: flag(|rule| rule.input_accepted),
                behaviour_matches: flag(|rule| rule.behaviour_matches),
                verified_on_platform: last(|rule| rule.verified_on_platform.as_ref())
                    .unwrap_or_default(),
                pending,
            },
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn draft(id: &str, group: Option<&str>) -> Draft {
        Draft {
            id: id.to_owned(),
            source: "NeeView/A.cs".to_owned(),
            expected: format!("{id} works."),
            defaults: toml::Table::new(),
            group: group.map(str::to_owned),
        }
    }

    const SEED: &str = r#"
        [pending]
        P0 = "phase-1"
        P1 = "phase-2"

        [[rules]]
        group = "Move"
        tier = "P1"
        owner = "lt-core"

        [[rules]]
        prefix = "cfg."
        tier = "P2"
        owner = "lt-settings"

        [[rules]]
        prefix = "cfg.Susie."
        tier = "P3"
        owner = "lt-format-host"
        platforms = ["windows"]
        note = "Windows only."

        [[rules]]
        ids = ["cmd.Next"]
        tier = "P0"

        [[rules]]
        ids = ["cmd.Next", "cfg.Book.Ratio"]
        tests = ["test:lt-core::next_turns"]
        input_accepted = true
        behaviour_matches = true
        verified_on_platform = ["x11"]
        expected = "Turns."
    "#;

    fn drafts() -> Vec<Draft> {
        vec![
            draft("cmd.Next", Some("Move")),
            draft("cmd.First", Some("Move")),
            draft("cfg.Book.Ratio", None),
            draft("cfg.Susie.IsEnabled", None),
        ]
    }

    #[test]
    fn most_specific_rule_wins_per_field_and_untested_reading_rows_are_pending() {
        let rows = Seed::parse(SEED).unwrap().apply(drafts()).unwrap();
        let next = &rows[0];
        assert_eq!(
            (next.tier, next.owner.as_str(), next.expected.as_str()),
            (Tier::P0, "lt-core", "Turns.")
        );
        assert_eq!(next.tests, ["test:lt-core::next_turns"]);
        assert_eq!(
            next.status,
            Status {
                input_accepted: true,
                behaviour_matches: true,
                verified_on_platform: vec!["x11".to_owned()],
                pending: None
            }
        );
        let first = &rows[1];
        assert_eq!(
            (
                first.tier,
                first.status.pending.as_deref(),
                first.expected.as_str()
            ),
            (Tier::P1, Some("phase-2"), "cmd.First works.")
        );
        assert_eq!(first.platforms, PLATFORMS);
        assert_eq!(
            (rows[2].tier, rows[2].status.pending.as_deref()),
            (Tier::P2, None)
        );
        let susie = &rows[3];
        assert_eq!(
            (susie.tier, susie.owner.as_str()),
            (Tier::P3, "lt-format-host")
        );
        assert_eq!(
            (susie.platforms.as_slice(), susie.expected.as_str()),
            (
                &["windows".to_owned()][..],
                "cfg.Susie.IsEnabled works. Windows only."
            )
        );
    }

    fn error(seed: &str, drafts: Vec<Draft>) -> String {
        match Seed::parse(seed) {
            Ok(seed) => seed.apply(drafts).unwrap_err().to_string(),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn rows_without_a_tier_or_owner_are_rejected() {
        let seed = "[pending]\n[[rules]]\nprefix = \"cmd.\"\ntier = \"P2\"\n[[rules]]\nprefix = \"cfg.\"\nowner = \"lt-core\"";
        assert_eq!(
            error(seed, vec![draft("cmd.A", None), draft("cfg.B", None)]),
            "row `cmd.A` has no seed rule that sets `owner`"
        );
        assert_eq!(
            error(seed, vec![draft("cfg.B", None), draft("cmd.A", None)]),
            "row `cfg.B` has no seed rule that sets `tier`"
        );
    }

    #[test]
    fn equally_specific_rules_cannot_give_a_row_two_owners_or_tiers() {
        let two_owners = "[pending]\n[[rules]]\nids = [\"a.b\"]\ntier = \"P2\"\nowner = \"lt-core\"\n[[rules]]\nids = [\"a.b\"]\nowner = \"lt-ui\"";
        assert_eq!(
            error(two_owners, vec![draft("a.b", None)]),
            "row `a.b`: equally specific seed rules set `owner` to `lt-core` and `lt-ui`"
        );
        let two_tiers = "[pending]\n[[rules]]\nprefix = \"a.\"\ntier = \"P2\"\nowner = \"lt-core\"\n[[rules]]\nprefix = \"a.\"\ntier = \"P3\"";
        assert_eq!(
            error(two_tiers, vec![draft("a.b", None)]),
            "row `a.b`: equally specific seed rules set `tier` to `P2` and `P3`"
        );
    }

    #[test]
    fn stale_rules_duplicate_rows_and_bad_selectors_are_rejected() {
        let base = "[pending]\n[[rules]]\nprefix = \"a.\"\ntier = \"P2\"\nowner = \"lt-core\"\n";
        let stale_id = format!("{base}[[rules]]\nids = [\"a.b\", \"a.gone\"]\ntests = []");
        assert_eq!(
            error(&stale_id, vec![draft("a.b", None)]),
            "stale seed: id `a.gone` matches no row"
        );
        let stale_group = format!("{base}[[rules]]\ngroup = \"Move\"\ntier = \"P1\"");
        assert_eq!(
            error(&stale_group, vec![draft("a.b", None)]),
            "stale seed: group `Move` matches no row"
        );
        let stale_prefix = format!("{base}[[rules]]\nprefix = \"zz.\"\ntier = \"P1\"");
        assert_eq!(
            error(&stale_prefix, vec![draft("a.b", None)]),
            "stale seed: prefix `zz.` matches no row"
        );
        let empty_ids = format!("{base}[[rules]]\nids = []");
        assert_eq!(
            error(&empty_ids, vec![draft("a.b", None)]),
            "stale seed: a rule with empty `ids` matches no row"
        );
        assert_eq!(
            error(base, vec![draft("a.b", None), draft("a.b", None)]),
            "duplicate row id `a.b`"
        );
        let none = "[pending]\n[[rules]]\ntier = \"P2\"";
        assert_eq!(
            error(none, Vec::new()),
            "seed rule 1 needs exactly one of `ids`, `prefix` and `group`"
        );
        let both = "[pending]\n[[rules]]\nprefix = \"a\"\ngroup = \"b\"";
        assert_eq!(
            error(both, Vec::new()),
            "seed rule 1 needs exactly one of `ids`, `prefix` and `group`"
        );
        assert!(
            error(
                "[pending]\n[[rules]]\nprefix = \"a\"\nbogus = 1",
                Vec::new()
            )
            .starts_with("seed: ")
        );
    }

    #[test]
    fn reading_tier_rows_need_a_pending_milestone_in_the_seed() {
        let seed = "[pending]\nP1 = \"phase-2\"\n[[rules]]\nprefix = \"a.\"\ntier = \"P0\"\nowner = \"lt-core\"";
        assert_eq!(
            error(seed, vec![draft("a.b", None)]),
            "seed `[pending]` names no milestone for tier P0"
        );
    }
}
