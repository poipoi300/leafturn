//! What quick-open finds for a query. Pure, so ranking, highlights and
//! filters are tested without a window, and fast enough to rank thousands
//! of entries on every keystroke.
//!
//! An entry matches when the query's letters occur in its name in order,
//! ignoring case, spaces and punctuation, or when each of the query's words
//! does. An exact name beats a prefix, a prefix beats a run that starts a
//! word, that beats a run inside a word, and that beats letters spread
//! through the name, where word starts and neighbouring letters count for
//! more. The detail line (a path, a playlist, a page number) matches too, for
//! less. A bare number names that page exactly. Ties keep the corpus order:
//! recent books newest first, then bookmarks, playlists and the book's
//! pages, so a ranking depends on nothing but the query.

/// Where an entry comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    /// A book in the library's history.
    History,
    /// A bookmarked book.
    Bookmark,
    /// A playlist or an entry of one.
    Playlist,
    /// A page of the open book.
    Page,
}

impl Category {
    /// Every category, in corpus order.
    pub const ALL: [Self; 4] = [Self::History, Self::Bookmark, Self::Playlist, Self::Page];

    /// The badge a row shows.
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::History => "Recent",
            Self::Bookmark => "Bookmark",
            Self::Playlist => "Playlist",
            Self::Page => "Page",
        }
    }

    /// The filter's name, which a query may start with, followed by a colon.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::History => "history",
            Self::Bookmark => "bookmarks",
            Self::Playlist => "playlists",
            Self::Page => "pages",
        }
    }

    /// The one letter that filters by the category: `h:`, `b:`, `l:`, `p:`.
    #[must_use]
    pub const fn key(self) -> char {
        match self {
            Self::History => 'h',
            Self::Bookmark => 'b',
            Self::Playlist => 'l',
            Self::Page => 'p',
        }
    }
}

/// One thing quick-open can open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Where it comes from.
    pub category: Category,
    /// The name a row shows and a query matches first.
    pub label: String,
    /// The line beneath, which a query matches for less.
    pub detail: String,
    /// The one-based page number a bare number names, for a page.
    pub number: Option<usize>,
}

/// A name's letters and digits, lower-cased, and for each whether it starts
/// a word and which character of the name it came from.
#[derive(Clone, Debug, Default)]
struct Letters {
    text: Vec<char>,
    starts: Vec<bool>,
    source: Vec<usize>,
}

impl Letters {
    fn new(name: &str) -> Self {
        let mut letters = Self::default();
        let mut previous: Option<char> = None;
        for (index, c) in name.chars().enumerate() {
            if c.is_alphanumeric() {
                // After a separator, at a lower-to-upper change or between
                // letters and digits.
                let start = previous.is_none_or(|p| {
                    !p.is_alphanumeric()
                        || (p.is_lowercase() && c.is_uppercase())
                        || (p.is_alphabetic() != c.is_alphabetic())
                });
                for lower in c.to_lowercase() {
                    letters.text.push(lower);
                    letters.starts.push(start);
                    letters.source.push(index);
                }
            }
            previous = Some(c);
        }
        letters
    }
}

/// A query: an optional category filter and the words to find.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// Only this category, when the query starts with its filter.
    pub filter: Option<Category>,
    terms: Vec<Vec<char>>,
    number: Option<usize>,
}

impl Query {
    /// Reads a query. A first word ending in a colon filters by category: one
    /// letter (`h:`, `b:`, `l:`, `p:`) or the start of a filter's name that
    /// only it has (`hist:`, `pl:`, `pages:`).
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let text = text.trim_start();
        let (filter, rest) = text
            .split_once(':')
            .and_then(|(head, rest)| {
                // `p:\comics` is a Windows path, not the pages filter.
                if rest.starts_with(['\\', '/']) {
                    return None;
                }
                let head = head.trim().to_lowercase();
                filter(&head).map(|category| (Some(category), rest))
            })
            .unwrap_or((None, text));
        let rest = rest.trim();
        Self {
            filter,
            terms: rest
                .split_whitespace()
                .map(compact)
                .filter(|term| !term.is_empty())
                .collect(),
            number: rest
                .parse::<usize>()
                .ok()
                .filter(|_| rest.bytes().all(|b| b.is_ascii_digit())),
        }
    }

    /// Whether the query asks for words, not just a category.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }
}

fn filter(head: &str) -> Option<Category> {
    let mut chars = head.chars();
    if let (Some(key), None) = (chars.next(), chars.next()) {
        return Category::ALL
            .into_iter()
            .find(|category| category.key() == key);
    }
    let mut found = Category::ALL
        .into_iter()
        .filter(|category| !head.is_empty() && category.name().starts_with(head));
    match (found.next(), found.next()) {
        (Some(category), None) => Some(category),
        _ => None,
    }
}

/// Lower-case letters and digits, without spaces and punctuation.
fn compact(text: &str) -> Vec<char> {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// One entry a query found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// The entry's place in the corpus.
    pub index: usize,
    /// Higher is better. Zero for a query without words.
    pub score: u32,
    /// The characters of the label that matched, by position, ascending.
    pub highlights: Vec<usize>,
}

/// Entries, prepared once so every keystroke ranks them quickly.
#[derive(Clone, Debug, Default)]
pub struct Corpus {
    entries: Vec<Entry>,
    labels: Vec<Letters>,
    details: Vec<Letters>,
}

impl Corpus {
    /// The corpus of `entries`, in the order ties keep.
    #[must_use]
    pub fn new(entries: Vec<Entry>) -> Self {
        let labels = entries
            .iter()
            .map(|entry| Letters::new(&entry.label))
            .collect();
        let details = entries
            .iter()
            .map(|entry| Letters::new(&entry.detail))
            .collect();
        Self {
            entries,
            labels,
            details,
        }
    }

    /// The entries, in corpus order.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// How many entries each category has, in [`Category::ALL`] order.
    #[must_use]
    pub fn counts(&self) -> [usize; 4] {
        let mut counts = [0; 4];
        for entry in &self.entries {
            counts[entry.category as usize] += 1;
        }
        counts
    }

    /// The entries `query` finds, best first.
    #[must_use]
    pub fn search(&self, query: &Query) -> Vec<Hit> {
        let wanted = |index: &usize| {
            query
                .filter
                .is_none_or(|filter| self.entries[*index].category == filter)
        };
        if query.is_empty() {
            return (0..self.entries.len())
                .filter(wanted)
                .map(|index| Hit {
                    index,
                    score: 0,
                    highlights: Vec::new(),
                })
                .collect();
        }
        let joined: Vec<char> = query.terms.concat();
        let mut hits: Vec<Hit> = (0..self.entries.len())
            .filter(wanted)
            .filter_map(|index| self.score(index, query, &joined))
            .collect();
        hits.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then(left.index.cmp(&right.index))
        });
        hits
    }

    fn score(&self, index: usize, query: &Query, joined: &[char]) -> Option<Hit> {
        if query.number.is_some() && query.number == self.entries[index].number {
            return Some(Hit {
                index,
                score: EXACT * 2,
                highlights: Vec::new(),
            });
        }
        let label = &self.labels[index];
        let mut highlights = Vec::new();
        let in_label = match_name(&query.terms, joined, label, &mut highlights);
        // The detail counts for half, and lights up nothing in the label.
        let in_detail = match_name(&query.terms, joined, &self.details[index], &mut Vec::new())
            .map(|score| score / 2);
        let score = match (in_label, in_detail) {
            (Some(label), Some(detail)) if detail > label => {
                highlights.clear();
                detail
            }
            (Some(label), _) => label,
            (None, detail) => detail?,
        };
        // Letters are in name order, and a character that lower-cases to
        // several letters lights up once.
        highlights.sort_unstable();
        let mut highlights: Vec<usize> =
            highlights.into_iter().map(|at| label.source[at]).collect();
        highlights.dedup();
        Some(Hit {
            index,
            score,
            highlights,
        })
    }
}

const EXACT: u32 = 4000;
const PREFIX: u32 = 3000;
const WORD_START: u32 = 2000;
const INSIDE: u32 = 1000;

/// The best of the query as one run of letters and the sum of its words,
/// each against the whole name, with the letters that matched. None when the
/// name does not match.
fn match_name(
    terms: &[Vec<char>],
    joined: &[char],
    name: &Letters,
    highlights: &mut Vec<usize>,
) -> Option<u32> {
    let mut whole = Vec::new();
    let whole_score = term_score(joined, name, &mut whole);
    let mut words = Vec::new();
    let words_score = if terms.len() > 1 {
        terms
            .iter()
            .map(|term| term_score(term, name, &mut words))
            .sum::<Option<u32>>()
    } else {
        None
    };
    match (whole_score, words_score) {
        (Some(whole_score), Some(words_score)) if words_score > whole_score => {
            highlights.extend(words);
            Some(words_score)
        }
        (Some(whole_score), _) => {
            highlights.extend(whole);
            Some(whole_score)
        }
        (None, Some(words_score)) => {
            highlights.extend(words);
            Some(words_score)
        }
        (None, None) => None,
    }
}

/// How well one run of letters matches a name, adding the letters it used.
fn term_score(term: &[char], name: &Letters, used: &mut Vec<usize>) -> Option<u32> {
    let text = &name.text;
    if term.is_empty() || term.len() > text.len() {
        return None;
    }
    // Letters in order, taken as early as possible: the cheap test every
    // entry gets, which most entries fail before anything is allocated.
    let mut rest = text.iter();
    if !term.iter().all(|wanted| rest.any(|c| c == wanted)) {
        return None;
    }
    let mut found = Vec::with_capacity(term.len());
    let mut position = 0;
    for wanted in term {
        let at = text[position..]
            .iter()
            .position(|c| c == wanted)
            .expect("the letters occur in order")
            + position;
        found.push(at);
        position = at + 1;
    }
    // Longer runs are worth more, and a shorter name is a closer match.
    let fit = |base: u32| {
        let length = u32::try_from(term.len()).unwrap_or(u32::MAX);
        let spare = u32::try_from(text.len() - term.len()).unwrap_or(u32::MAX);
        base + length.saturating_mul(8).saturating_sub(spare.min(200))
    };
    let run = |at: usize| (at..at + term.len()).collect::<Vec<_>>();
    if text.as_slice() == term {
        used.extend(run(0));
        return Some(EXACT);
    }
    if text.starts_with(term) {
        used.extend(run(0));
        return Some(fit(PREFIX));
    }
    let runs: Vec<usize> = text
        .windows(term.len())
        .enumerate()
        .filter(|(_, window)| *window == term)
        .map(|(at, _)| at)
        .collect();
    if let Some(&at) = runs.iter().find(|at| name.starts[**at]) {
        used.extend(run(at));
        return Some(fit(WORD_START));
    }
    if let Some(&at) = runs.first() {
        used.extend(run(at));
        return Some(fit(INSIDE));
    }
    let mut score: u32 = 0;
    for (index, &at) in found.iter().enumerate() {
        score += 1;
        if name.starts[at] {
            score += 10;
        }
        if index > 0 && found[index - 1] + 1 == at {
            score += 5;
        }
    }
    used.extend(found);
    Some(score)
}

#[cfg(test)]
pub(super) mod tests;
