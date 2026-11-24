//! Choosing the page a reopened book starts on.
//!
//! NeeView 46.3 remembers the entry name of the page that was showing and,
//! on open, starts at the first entry with that name (`Book.SetStartPage`,
//! commit 686a433). A sort change, a rewritten archive or a repeated name can
//! then land on a different scan with no sign of it. Leafturn resolves the
//! saved occurrence instead, and anything it cannot verify starts at the
//! first page and says why.

use lt_core::{
    book_setting::{BookSetting, BookSettingPolicy, PageSelectMode},
    locator::{PageLocator, Resolution},
    spread::Half,
};

use crate::store::{ReadingMemory, SavedOccurrence};

/// What the opened book can say about a remembered page.
pub trait OpenedPages {
    /// The number of pages in the order the book opened in.
    fn count(&self) -> usize;

    /// Reconciles a durable locator with the opened pages, naming the page
    /// by its ordinal in the opened order.
    fn resolve(&self, locator: &PageLocator) -> Resolution<usize>;

    /// The pages whose entry name is `entry_name`, for memory that holds only
    /// a name, such as a record imported from NeeView.
    fn named(&self, entry_name: &str) -> NameMatches;
}

/// The pages sharing one entry name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameMatches {
    /// No page has the name.
    None,
    /// Exactly one page has it.
    One(usize),
    /// Several pages have it. `first` is the one NeeView picks.
    Several {
        /// The lowest ordinal with the name.
        first: usize,
    },
}

/// How firmly a remembered page was identified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// The saved occurrence in the revision it was saved from.
    Exact,
    /// The saved occurrence, moved or rewritten, recognised by independent
    /// evidence that only one page carries.
    Recovered,
    /// The only page with the remembered entry name.
    ByName,
    /// The first of several pages with the remembered entry name, as NeeView
    /// chooses. Nothing separates the others, so a reader may want to say so.
    FirstOfSeveral,
}

/// Why a book starts at its first page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// Nothing is remembered for this book.
    Nothing,
    /// The page policy is `Default`, which never resumes.
    Policy,
    /// The book was left on its last frame and the policy restarts it.
    LastPage,
    /// No page matches the remembered one.
    Missing,
    /// A page sits at the remembered place but is not the remembered scan.
    Changed,
    /// Several pages could be the remembered one and nothing separates them.
    Ambiguous,
}

impl Start {
    /// Whether the reader lost a position it had, and should say so, rather
    /// than begin because nothing was asked of it.
    #[must_use]
    pub const fn lost_position(self) -> bool {
        matches!(self, Self::Missing | Self::Changed | Self::Ambiguous)
    }
}

/// Where a reopened book starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resume {
    /// The remembered page, on the remembered half of a divided page.
    Open {
        /// Ordinal in the order the book opened in.
        index: usize,
        /// The physical half to show if the page divides.
        half: Option<Half>,
        /// How the page was identified.
        found: Found,
    },
    /// The first page.
    Start(Start),
}

impl Resume {
    /// The ordinal to open on.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Open { index, .. } => index,
            Self::Start(_) => 0,
        }
    }

    /// The half to open on, if any.
    #[must_use]
    pub const fn half(self) -> Option<Half> {
        match self {
            Self::Open { half, .. } => half,
            Self::Start(_) => None,
        }
    }
}

/// Decides where a book starts from its memory and the opening policy.
///
/// `opened` is the settings mixed for this open (`BookSettingPolicy::mix`),
/// which decide whether the last frame holds one page or two. A guess never
/// stands in for a verified page: a missing, changed or ambiguous occurrence
/// starts at the first page.
#[must_use]
pub fn resume(
    memory: Option<&ReadingMemory>,
    policy: &BookSettingPolicy,
    opened: &BookSetting,
    pages: &impl OpenedPages,
) -> Resume {
    if policy.page == PageSelectMode::Default {
        return Resume::Start(Start::Policy);
    }
    let Some(memory) = memory else {
        return Resume::Start(Start::Nothing);
    };
    let located = match &memory.occurrence {
        Some(SavedOccurrence::Exact(locator)) => locate(locator, pages, Found::Exact),
        Some(SavedOccurrence::LegacyFirstMatch(locator)) => {
            locate(locator, pages, Found::FirstOfSeveral)
        }
        None if memory.setting.page.is_empty() => Err(Start::Nothing),
        None => match pages.named(&memory.setting.page) {
            NameMatches::None => Err(Start::Missing),
            NameMatches::One(index) => Ok((index, Found::ByName)),
            NameMatches::Several { first } => Ok((first, Found::FirstOfSeveral)),
        },
    };
    let (index, found) = match located {
        Ok((index, found)) if index < pages.count() => (index, found),
        Ok(_) => return Resume::Start(Start::Missing),
        Err(start) => return Resume::Start(start),
    };
    if policy.start_index(Some(index), pages.count(), opened) != index {
        return Resume::Start(Start::LastPage);
    }
    Resume::Open {
        index,
        half: memory.half,
        found,
    }
}

fn locate(
    locator: &PageLocator,
    pages: &impl OpenedPages,
    saved: Found,
) -> Result<(usize, Found), Start> {
    match pages.resolve(locator) {
        Resolution::Exact(index) => Ok((index, saved)),
        Resolution::Recovered(index) => Ok((index, Found::Recovered)),
        Resolution::Missing => Err(Start::Missing),
        Resolution::Changed => Err(Start::Changed),
        Resolution::Ambiguous => Err(Start::Ambiguous),
    }
}
