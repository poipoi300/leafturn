//! The process-wide interface language and layout direction.
//!
//! Views read the active localizer whenever they render, so switching the
//! language takes effect on the next frame. [`generation`] changes with every
//! switch, so a cache of localized text knows when to rebuild.

use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};

use crate::language::{Language, UiDirection};
use crate::localizer::Localizer;

static LANGUAGE: AtomicUsize = AtomicUsize::new(0);
/// 0 follows the language, 1 forces left to right, 2 right to left.
static DIRECTION: AtomicU8 = AtomicU8::new(0);
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// The active interface language. English until one is set.
#[must_use]
pub fn ui_language() -> Language {
    Language::ALL[LANGUAGE.load(Ordering::Acquire)]
}

/// The localizer of the active interface language.
#[must_use]
pub fn ui() -> &'static Localizer {
    Localizer::shared(ui_language())
}

/// Makes `language` the interface language. Returns whether it changed.
pub fn set_ui_language(language: Language) -> bool {
    let changed = LANGUAGE.swap(language.index(), Ordering::AcqRel) != language.index();
    if changed {
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
    changed
}

/// The direction the interface lays out in: the forced one if any, else the
/// active language's. A book's reading order never enters into it.
#[must_use]
pub fn ui_direction() -> UiDirection {
    match DIRECTION.load(Ordering::Acquire) {
        1 => UiDirection::LeftToRight,
        2 => UiDirection::RightToLeft,
        _ => ui_language().direction(),
    }
}

/// Forces the interface direction, or with `None` lets it follow the
/// language again. Returns whether the effective direction changed.
pub fn set_ui_direction(direction: Option<UiDirection>) -> bool {
    let before = ui_direction();
    let code = match direction {
        None => 0,
        Some(UiDirection::LeftToRight) => 1,
        Some(UiDirection::RightToLeft) => 2,
    };
    DIRECTION.store(code, Ordering::Release);
    let changed = ui_direction() != before;
    if changed {
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }
    changed
}

/// A number that changes whenever the language or the direction does.
#[must_use]
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The state is process-wide: this relies on nextest running each test in
    // its own process.
    #[test]
    fn switching_language_and_direction_is_seen_by_every_reader() {
        assert_eq!(ui_language(), Language::English);
        assert_eq!(ui().language(), Language::English);
        let start = generation();

        assert!(set_ui_language(Language::Japanese));
        assert!(!set_ui_language(Language::Japanese));
        assert_eq!(ui().language(), Language::Japanese);
        assert_eq!(generation(), start + 1);
        assert_eq!(ui_direction(), UiDirection::LeftToRight);

        assert!(set_ui_direction(Some(UiDirection::RightToLeft)));
        assert_eq!(ui_direction(), UiDirection::RightToLeft);
        assert_eq!(generation(), start + 2);
        assert!(!set_ui_direction(Some(UiDirection::RightToLeft)));
        // Forcing the direction the language already has changes nothing.
        assert!(set_ui_direction(Some(UiDirection::LeftToRight)));
        assert!(!set_ui_direction(None));
        assert_eq!(ui_direction(), UiDirection::LeftToRight);
        assert_eq!(generation(), start + 3);

        assert!(set_ui_language(Language::English));
        assert_eq!(ui_language(), Language::English);
    }
}
