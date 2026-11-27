//! What the palette finds for a query, and what a parameter prompt accepts.
//! Both are pure, so ranking and validation are tested without a window.

use std::fmt;

use lt_command::{Argument, ArgumentKind, Background, CommandId, CommandSpec, Direction};
use lt_core::{book_setting::ReadOrder, strip::StripOrientation};

/// Which of a command's names a query matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    /// The title, in the interface language or in English, or NeeView's
    /// English display name.
    Title,
    /// The dotted ID.
    Id,
    /// A NeeView name, current or retired.
    Alias(&'static str),
}

/// One command a query found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Hit {
    /// The command.
    pub id: CommandId,
    /// The name that matched best.
    pub field: Field,
    /// Higher is better. Zero for an empty query.
    pub score: u32,
}

/// The commands `query` finds among `commands`, best first.
///
/// A command's names are its title in the interface language and in
/// English, NeeView's English display name, its dotted ID, its NeeView
/// command names, and NeeView's display names, in English and the interface
/// language, for the commands that fix one of its arguments ("Full screen
/// OFF" is `CancelFullScreen`). A query in either language, or a NeeView
/// user's habit, finds it. A query matches a name when its letters occur there in order,
/// ignoring case, spaces and punctuation, or when each of its words does. An exact name
/// beats a prefix, a prefix beats a run inside a word, and that beats letters
/// spread across the name, where word starts and runs count for more. Ties
/// keep the commands in roster order, so a ranking never depends on anything
/// but the query. An empty query lists every command in roster order.
pub(super) fn search<'a>(
    query: &str,
    commands: impl IntoIterator<Item = &'a CommandSpec>,
) -> Vec<Hit> {
    // A word of punctuation alone asks for nothing.
    let terms: Vec<Vec<char>> = query
        .split_whitespace()
        .map(compact)
        .filter(|term| !term.is_empty())
        .collect();
    let mut hits: Vec<(usize, Hit)> = commands
        .into_iter()
        .enumerate()
        .filter_map(|(order, spec)| {
            if terms.is_empty() {
                return Some((
                    order,
                    Hit {
                        id: spec.id,
                        field: Field::Title,
                        score: 0,
                    },
                ));
            }
            let fields = [
                (Field::Title, crate::i18n::command_title(spec)),
                (Field::Title, spec.title),
                (
                    Field::Title,
                    crate::i18n::neeview_title(spec).unwrap_or_default(),
                ),
                (Field::Id, spec.id.as_str()),
            ]
            .into_iter()
            .chain(spec.aliases().map(|alias| (Field::Alias(alias), alias)))
            .chain(
                crate::i18n::neeview_fixed_names(spec)
                    .map(|(alias, display)| (Field::Alias(alias), display)),
            );
            let mut best: Option<Hit> = None;
            for (field, name) in fields {
                if let Some(score) = name_score(&terms, name)
                    && best.is_none_or(|hit| score > hit.score)
                {
                    best = Some(Hit {
                        id: spec.id,
                        field,
                        score,
                    });
                }
            }
            best.map(|hit| (order, hit))
        })
        .collect();
    hits.sort_by(|(left_order, left), (right_order, right)| {
        right
            .score
            .cmp(&left.score)
            .then(left_order.cmp(right_order))
    });
    hits.into_iter().map(|(_, hit)| hit).collect()
}

/// Lower-case letters and digits, without spaces and punctuation.
fn compact(text: &str) -> Vec<char> {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// A name's letters and digits, each marked when it starts a word: after a
/// separator, at a lower-to-upper case change or between letters and digits.
fn letters(name: &str) -> Vec<(char, bool)> {
    let mut letters = Vec::with_capacity(name.len());
    let mut previous: Option<char> = None;
    for c in name.chars() {
        if c.is_alphanumeric() {
            let start = previous.is_none_or(|p| {
                !p.is_alphanumeric()
                    || (p.is_lowercase() && c.is_uppercase())
                    || (p.is_alphabetic() != c.is_alphabetic())
            });
            letters.extend(c.to_lowercase().map(|lower| (lower, start)));
        }
        previous = Some(c);
    }
    letters
}

/// The best of the query as one run of letters and the sum of its words, each
/// against the whole name. None when the name does not match.
fn name_score(terms: &[Vec<char>], name: &str) -> Option<u32> {
    let name = letters(name);
    let joined: Vec<char> = terms.concat();
    let whole = term_score(&joined, &name);
    let words = if terms.len() > 1 {
        terms
            .iter()
            .map(|term| term_score(term, &name))
            .sum::<Option<u32>>()
    } else {
        None
    };
    whole.max(words)
}

/// How well one run of letters matches a name.
fn term_score(term: &[char], name: &[(char, bool)]) -> Option<u32> {
    const EXACT: u32 = 4000;
    const PREFIX: u32 = 3000;
    const WORD_START: u32 = 2000;
    const INSIDE: u32 = 1000;
    if term.is_empty() || term.len() > name.len() {
        return None;
    }
    let text: Vec<char> = name.iter().map(|(c, _)| *c).collect();
    // Longer runs are worth more, and a shorter name is a closer match.
    let fit = |base: u32| {
        let length = u32::try_from(term.len()).unwrap_or(u32::MAX);
        let spare = u32::try_from(name.len() - term.len()).unwrap_or(u32::MAX);
        base + length.saturating_mul(8).saturating_sub(spare.min(200))
    };
    if text == term {
        return Some(EXACT);
    }
    if text.starts_with(term) {
        return Some(fit(PREFIX));
    }
    let runs: Vec<usize> = text
        .windows(term.len())
        .enumerate()
        .filter(|(_, window)| *window == term)
        .map(|(at, _)| at)
        .collect();
    if runs.iter().any(|at| name[*at].1) {
        return Some(fit(WORD_START));
    }
    if !runs.is_empty() {
        return Some(fit(INSIDE));
    }
    // Letters in order, taken as early as possible.
    let mut score: u32 = 0;
    let mut position = 0;
    let mut last: Option<usize> = None;
    for wanted in term {
        let found = (position..text.len()).find(|at| text[*at] == *wanted)?;
        score += 1;
        if name[found].1 {
            score += 10;
        }
        if last.is_some_and(|last| last + 1 == found) {
            score += 5;
        }
        last = Some(found);
        position = found + 1;
    }
    Some(score)
}

/// One value a choice prompt offers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Choice {
    /// What the reader sees and types.
    pub label: &'static str,
    /// What the command runs with.
    pub argument: Argument,
}

/// What a command's parameter prompt asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Ask {
    /// A one-based page number up to the book's page count.
    Page {
        /// Pages in the open book's current order.
        count: usize,
    },
    /// One of a fixed set of values.
    Choice(&'static [Choice]),
}

const READ_ORDERS: &[Choice] = &[
    Choice {
        label: "Right to left",
        argument: Argument::ReadOrder(ReadOrder::RightToLeft),
    },
    Choice {
        label: "Left to right",
        argument: Argument::ReadOrder(ReadOrder::LeftToRight),
    },
];

const BACKGROUNDS: &[Choice] = &[
    Choice {
        label: "Themed",
        argument: Argument::Background(Background::Themed),
    },
    Choice {
        label: "Black",
        argument: Argument::Background(Background::Black),
    },
    Choice {
        label: "White",
        argument: Argument::Background(Background::White),
    },
    Choice {
        label: "Auto",
        argument: Argument::Background(Background::Auto),
    },
    Choice {
        label: "Checkerboard",
        argument: Argument::Background(Background::Check),
    },
    Choice {
        label: "Dark checkerboard",
        argument: Argument::Background(Background::CheckDark),
    },
    Choice {
        label: "Custom",
        argument: Argument::Background(Background::Custom),
    },
];

/// NeeView's `ViewScroll` defaults: a quarter of the view, crossing over.
const fn pan(direction: Direction) -> Argument {
    Argument::Pan {
        direction,
        fraction: 0.25,
        allow_cross_scroll: true,
    }
}

const PANS: &[Choice] = &[
    Choice {
        label: "Up",
        argument: pan(Direction::Up),
    },
    Choice {
        label: "Down",
        argument: pan(Direction::Down),
    },
    Choice {
        label: "Left",
        argument: pan(Direction::Left),
    },
    Choice {
        label: "Right",
        argument: pan(Direction::Right),
    },
];

const STRIP_ORIENTATIONS: &[Choice] = &[
    Choice {
        label: "Horizontal",
        argument: Argument::StripOrientation(StripOrientation::Horizontal),
    },
    Choice {
        label: "Vertical",
        argument: Argument::StripOrientation(StripOrientation::Vertical),
    },
];

impl Ask {
    /// The prompt for a parameter of `kind`, when a reader can type one. A
    /// book with no pages has no page to ask for.
    pub fn new(kind: ArgumentKind, page_count: usize) -> Option<Self> {
        match kind {
            ArgumentKind::PageNumber => {
                (page_count > 0).then_some(Self::Page { count: page_count })
            }
            ArgumentKind::ReadOrder => Some(Self::Choice(READ_ORDERS)),
            ArgumentKind::Background => Some(Self::Choice(BACKGROUNDS)),
            ArgumentKind::Pan => Some(Self::Choice(PANS)),
            // The profiles are the user's, so there is no fixed list to
            // offer; the Effects panel picks one, and the palette runs the
            // default profile.
            ArgumentKind::EffectProfile => None,
            ArgumentKind::StripOrientation => Some(Self::Choice(STRIP_ORIENTATIONS)),
            // These always have a default, so the palette never asks.
            ArgumentKind::Reversible
            | ArgumentKind::ScrollPage
            | ArgumentKind::PageModeLoop
            | ArgumentKind::Toggle
            | ArgumentKind::StretchCycle
            | ArgumentKind::StretchToggle
            | ArgumentKind::Zoom
            | ArgumentKind::Rotate
            | ArgumentKind::Focus => None,
        }
    }

    /// The choices offered, which are none for a page number.
    pub const fn choices(self) -> &'static [Choice] {
        match self {
            Self::Page { .. } => &[],
            Self::Choice(choices) => choices,
        }
    }

    /// What the field says before anything is typed.
    pub fn placeholder(self) -> String {
        match self {
            Self::Page { count } => format!("Page number, 1 to {count}"),
            Self::Choice(choices) => {
                let labels: Vec<&str> = choices.iter().map(|choice| choice.label).collect();
                labels.join(", ")
            }
        }
    }

    /// The label of the choice that runs `argument`, to fill the field with.
    pub fn label(self, argument: Argument) -> Option<&'static str> {
        self.choices()
            .iter()
            .find(|choice| choice.argument == argument)
            .map(|choice| choice.label)
    }

    /// The argument `text` asks for. A choice is named by its label or a
    /// NeeView name of `spec` that supplies it, in full or by a prefix only
    /// it has, ignoring case, spaces and punctuation.
    pub fn parse(self, text: &str, spec: &CommandSpec) -> Result<Argument, PromptError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(PromptError::Empty);
        }
        match self {
            Self::Page { count } => {
                let number: usize = text
                    .parse()
                    .map_err(|_| PromptError::NotANumber(text.to_owned()))?;
                if number == 0 || number > count {
                    return Err(PromptError::OutOfRange { number, count });
                }
                Ok(Argument::PageNumber(number))
            }
            Self::Choice(choices) => {
                let typed = compact(text);
                if typed.is_empty() {
                    return Err(PromptError::Unknown {
                        typed: text.to_owned(),
                        choices: self.placeholder(),
                    });
                }
                let names = choices
                    .iter()
                    .map(|choice| (choice.label, choice.argument))
                    .chain(
                        spec.legacy
                            .iter()
                            .filter_map(|source| Some((source.name, source.argument?))),
                    );
                let mut exact = None;
                let mut prefixed: Vec<Argument> = Vec::new();
                for (name, argument) in names {
                    let name = compact(name);
                    if name == typed {
                        exact = Some(argument);
                    } else if name.starts_with(&typed) && !prefixed.contains(&argument) {
                        prefixed.push(argument);
                    }
                }
                match (exact, prefixed.as_slice()) {
                    (Some(argument), _) | (None, &[argument]) => Ok(argument),
                    (None, []) => Err(PromptError::Unknown {
                        typed: text.to_owned(),
                        choices: self.placeholder(),
                    }),
                    (None, _) => Err(PromptError::Ambiguous(text.to_owned())),
                }
            }
        }
    }
}

/// Why a prompt refused what was typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PromptError {
    /// Nothing was typed.
    Empty,
    /// A page number has only digits.
    NotANumber(String),
    /// The page is not in the book.
    OutOfRange {
        /// What was typed.
        number: usize,
        /// The last page.
        count: usize,
    },
    /// No choice has that name.
    Unknown {
        /// What was typed.
        typed: String,
        /// The choices, listed.
        choices: String,
    },
    /// More than one choice starts that way.
    Ambiguous(String),
}

impl fmt::Display for PromptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("Type a value, or press Escape to go back."),
            Self::NotANumber(typed) => write!(f, "“{typed}” is not a page number."),
            Self::OutOfRange { number, count } => {
                write!(f, "Page {number} is not in this book. Enter 1 to {count}.")
            }
            Self::Unknown { typed, choices } => {
                write!(f, "“{typed}” is not one of: {choices}.")
            }
            Self::Ambiguous(typed) => {
                write!(f, "“{typed}” fits more than one choice. Type more of it.")
            }
        }
    }
}
