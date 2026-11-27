//! Fluent bundles for localised messages.
//! May use Fluent and locale data crates. Resource conversion lives in xtask.
//!
//! # Bundles
//!
//! `locales/<code>/neeview.ftl` holds NeeView 46.3's text in each of its nine
//! interface languages ([`Language`]) and `locales/neeview-shared.ftl` its
//! language-neutral aliases. `cargo run -p xtask -- restext2ftl` generates
//! them from upstream's `NeeView/Languages/*.restext` (MIT, see `NOTICE`) and
//! checks that every message renders exactly as NeeView renders it:
//!
//! * a resource key becomes the identifier [`message_id`] gives it
//!   (`BookConfig.ContentsSpace` is `BookConfig-ContentsSpace`);
//! * `{0}` and `{1}` become the variables `$arg0` and `$arg1`;
//! * `@Key` becomes a reference to that message, and `@#Key` a call to
//!   [`MENU_TEXT`], which drops the menu's access keys and ellipsis;
//! * a `Key:1` line becomes the `[1]` variant of a selection on `$arg0`.
//!
//! A language's bundle is English with the language's own messages on top,
//! then the shared aliases ([`bundle::assemble`]), so a missing translation
//! is NeeView's English text, as upstream falls back.
//!
//! # Leafturn's strings
//!
//! Leafturn's own strings are written in English beside the code that shows
//! them. [`Localizer::translate`] shows NeeView's translation where a string
//! names a NeeView message that says the same thing and the language
//! translates it; otherwise the English stands.
//!
//! # The interface language
//!
//! [`ui`] is the active [`Localizer`]. [`set_ui_language`] switches it for
//! every view at once, and [`ui_direction`] mirrors the layout for a
//! right-to-left language independently of any book's reading order.

pub mod bundle;
mod collation;
mod id;
mod language;
mod localizer;

mod active;

pub use active::{generation, set_ui_direction, set_ui_language, ui, ui_direction, ui_language};
pub use collation::NaturalCollator;
pub use fluent_bundle::FluentValue;
pub use id::{MENU_TEXT, arg_name, menu_text, message_id, positional};
pub use language::{Language, UiDirection};
pub use localizer::Localizer;
