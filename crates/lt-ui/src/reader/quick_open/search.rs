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

/// A name's letters and digits, lower-cased, and for each byte of them
/// whether its letter starts a word and which character of the name it came
/// from. They are a string because the standard library searches strings many
/// bytes at a time, and every keystroke searches every name.
#[derive(Clone, Debug, Default)]
struct Letters {
    text: String,
    /// How many letters `text` holds.
    count: usize,
    /// The [`letter_bit`] of each of them.
    present: u64,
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
                    letters.count += 1;
                    letters.present |= letter_bit(lower);
                    letters.starts.resize(letters.text.len(), start);
                    letters.source.resize(letters.text.len(), index);
                }
            }
            previous = Some(c);
        }
        letters
    }
}

/// The bit that stands for a letter in a set of them. Letters that share one
/// only cost a search that finds nothing.
const fn letter_bit(letter: char) -> u64 {
    1 << (letter as u32 % u64::BITS)
}

/// A query: an optional category filter and the words to find.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    /// Only this category, when the query starts with its filter.
    pub filter: Option<Category>,
    terms: Vec<Term>,
    /// The terms as one run of letters.
    joined: Term,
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
        let terms: Vec<Term> = rest
            .split_whitespace()
            .map(Term::new)
            .filter(|term| term.count > 0)
            .collect();
        Self {
            filter,
            joined: Term::new(rest),
            terms,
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

/// What a query looks for: lower-case letters and digits, without spaces and
/// punctuation.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Term {
    text: String,
    /// How many letters `text` holds.
    count: usize,
    /// The [`letter_bit`] of each of them.
    present: u64,
}

impl Term {
    fn new(text: &str) -> Self {
        let text: String = text
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        Self {
            count: text.chars().count(),
            present: text.chars().map(letter_bit).fold(0, |set, bit| set | bit),
            text,
        }
    }
}

/// One entry a query found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    /// The entry's place in the corpus.
    pub index: usize,
    /// Higher is better. Zero for a query without words.
    pub score: u32,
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
                .map(|index| Hit { index, score: 0 })
                .collect();
        }
        let mut hits: Vec<Hit> = (0..self.entries.len())
            .filter(wanted)
            .filter_map(|index| self.score(index, query).map(|score| Hit { index, score }))
            .collect();
        hits.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then(left.index.cmp(&right.index))
        });
        hits
    }

    /// The characters of entry `index`'s label that `query` matched, by
    /// position, ascending. Empty when the page number or the detail line
    /// ranked the entry. Ranking leaves this out: only the rows on screen
    /// need it, and a one-letter query finds nearly every entry.
    #[must_use]
    pub fn highlights(&self, query: &Query, index: usize) -> Vec<usize> {
        let label = &self.labels[index];
        let Some((score, reading)) = read_name(query, label) else {
            return Vec::new();
        };
        if self.score(index, query) != Some(score) {
            return Vec::new();
        }
        let mut letters = Vec::new();
        match reading {
            Reading::Whole => mark(&query.joined, label, &mut letters),
            Reading::Words => {
                for term in &query.terms {
                    mark(term, label, &mut letters);
                }
            }
        }
        // Letters are in name order, and a character that lower-cases to
        // several letters lights up once.
        letters.sort_unstable();
        let mut highlights: Vec<usize> = letters.into_iter().map(|at| label.source[at]).collect();
        highlights.dedup();
        highlights
    }

    fn score(&self, index: usize, query: &Query) -> Option<u32> {
        if query.number.is_some() && query.number == self.entries[index].number {
            return Some(NUMBERED);
        }
        let in_label = read_name(query, &self.labels[index]).map(|(score, _)| score);
        // The detail counts for half.
        let in_detail = read_name(query, &self.details[index]).map(|(score, _)| score / 2);
        in_label.max(in_detail)
    }
}

/// A page whose number is the query.
const NUMBERED: u32 = 8000;
const EXACT: u32 = 4000;
const PREFIX: u32 = 3000;
const WORD_START: u32 = 2000;
const INSIDE: u32 = 1000;

/// How a query matched a name.
#[derive(Clone, Copy)]
enum Reading {
    /// As one run of letters.
    Whole,
    /// Word by word.
    Words,
}

/// The best of the query as one run of letters and the sum of its words,
/// each against the whole name. None when the name does not match.
fn read_name(query: &Query, name: &Letters) -> Option<(u32, Reading)> {
    let whole = place(&query.joined, name).map(|(score, _)| score);
    let words = if query.terms.len() > 1 {
        query
            .terms
            .iter()
            .map(|term| place(term, name).map(|(score, _)| score))
            .sum::<Option<u32>>()
    } else {
        None
    };
    if words > whole {
        words.map(|score| (score, Reading::Words))
    } else {
        whole.map(|score| (score, Reading::Whole))
    }
}

/// Where a term's letters are in a name.
#[derive(Clone, Copy)]
enum Place {
    /// Side by side, from this byte on.
    Run(usize),
    /// In order, each as early as possible.
    Spread,
}

/// How well one run of letters matches a name, and where. Every keystroke
/// asks this of every name, so it allocates nothing.
fn place(term: &Term, name: &Letters) -> Option<(u32, Place)> {
    if term.count == 0 || term.count > name.count {
        return None;
    }
    // Most names lack a letter of the term, which this tells without a search.
    if term.present & !name.present != 0 {
        return None;
    }
    // Longer runs are worth more, and a shorter name is a closer match.
    let fit = |base: u32| {
        let length = u32::try_from(term.count).unwrap_or(u32::MAX);
        let spare = u32::try_from(name.count - term.count).unwrap_or(u32::MAX);
        base + length.saturating_mul(8).saturating_sub(spare.min(200))
    };
    let Some(mut run) = name.text.find(&term.text) else {
        return spread(term, name).map(|score| (score, Place::Spread));
    };
    if run == 0 {
        let score = if name.count == term.count {
            EXACT
        } else {
            fit(PREFIX)
        };
        return Some((score, Place::Run(0)));
    }
    // A later run that starts a word beats an earlier one inside a word.
    let first = run;
    while !name.starts[run] {
        // Runs may overlap, so look again from the next letter.
        let next = run + name.text[run..].chars().next().map_or(1, char::len_utf8);
        match name.text[next..].find(&term.text) {
            Some(at) => run = next + at,
            None => return Some((fit(INSIDE), Place::Run(first))),
        }
    }
    Some((fit(WORD_START), Place::Run(run)))
}

/// The score of a term's letters found in order, each as early as possible.
fn spread(term: &Term, name: &Letters) -> Option<u32> {
    let mut score = 0;
    let mut end = 0;
    for letter in term.text.chars() {
        let skipped = name.text[end..].find(letter)?;
        let at = end + skipped;
        score += 1;
        if name.starts[at] {
            score += 10;
        }
        if end > 0 && skipped == 0 {
            score += 5;
        }
        end = at + letter.len_utf8();
    }
    Some(score)
}

/// Adds the bytes of `name`'s letters that `term` matched.
fn mark(term: &Term, name: &Letters, letters: &mut Vec<usize>) {
    match place(term, name) {
        Some((_, Place::Run(at))) => letters.extend(at..at + term.text.len()),
        Some((_, Place::Spread)) => {
            let mut end = 0;
            for letter in term.text.chars() {
                if let Some(skipped) = name.text[end..].find(letter) {
                    letters.push(end + skipped);
                    end += skipped + letter.len_utf8();
                }
            }
        }
        None => {}
    }
}

#[cfg(test)]
pub(super) mod tests;
