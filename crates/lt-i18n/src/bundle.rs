//! One Fluent bundle per language, assembled the way NeeView loads its text.

use std::borrow::Borrow;

use fluent_bundle::{FluentError, FluentResource, concurrent::FluentBundle};
use unic_langid::LanguageIdentifier;

use crate::id::{MENU_TEXT, menu_text_function};

/// A bundle that can be shared between threads.
pub type Bundle<R> = FluentBundle<R>;

/// The resources of one language's bundle.
#[derive(Clone, Copy, Debug)]
pub struct Layers<R> {
    /// NeeView's English messages, which every language falls back to.
    pub english: R,
    /// The language's own messages, or `None` for English itself.
    pub own: Option<R>,
    /// NeeView's language-neutral aliases (`shared.restext`).
    pub shared: R,
}

/// Builds a language's bundle as `TextResourceFactory` and `TextResources`
/// build its text table: English first, each message the language defines
/// replacing the English one whole (case variants included), then the shared
/// aliases. [`MENU_TEXT`] is registered and Unicode isolation is off, as
/// upstream's `string.Format` inserts none.
///
/// # Errors
///
/// Returns the conflicts when a resource repeats an identifier or a shared
/// alias names a message a language defines. Upstream keeps the language's
/// text then; a converted bundle never conflicts.
pub fn assemble<R: Borrow<FluentResource>>(
    locale: LanguageIdentifier,
    layers: Layers<R>,
) -> Result<Bundle<R>, Vec<FluentError>> {
    let mut bundle = Bundle::new_concurrent(vec![locale]);
    bundle.set_use_isolating(false);
    bundle
        .add_function(MENU_TEXT, menu_text_function)
        .expect("a new bundle has no functions");
    let mut errors = Vec::new();
    if let Err(conflicts) = bundle.add_resource(layers.english) {
        errors.extend(conflicts);
    }
    if let Some(own) = layers.own {
        bundle.add_resource_overriding(own);
    }
    if let Err(conflicts) = bundle.add_resource(layers.shared) {
        errors.extend(conflicts);
    }
    if errors.is_empty() {
        Ok(bundle)
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use fluent_bundle::FluentArgs;

    use super::*;

    fn resource(source: &str) -> FluentResource {
        FluentResource::try_new(source.to_owned()).expect("test resources parse")
    }

    fn format(bundle: &Bundle<FluentResource>, id: &str, args: Option<&FluentArgs>) -> String {
        let pattern = bundle.get_message(id).unwrap().value().unwrap();
        let mut errors = Vec::new();
        let text = bundle
            .format_pattern(pattern, args, &mut errors)
            .into_owned();
        assert!(errors.is_empty(), "{errors:?}");
        text
    }

    #[test]
    fn a_language_replaces_whole_english_messages_and_keeps_the_rest() {
        let bundle = assemble(
            "ja".parse().unwrap(),
            Layers {
                english: resource(
                    "Page = { $arg0 ->\n    [1] { $arg0 } page\n   *[other] { $arg0 } pages\n}\nOnly = English only\n",
                ),
                own: Some(resource("Page = { $arg0 } ページ\n")),
                shared: resource(
                    "Alias = { Page }\nMenu = { MENU_TEXT(Open) }\nOpen = _Settings...\n",
                ),
            },
        )
        .unwrap();
        let mut one = FluentArgs::new();
        one.set("arg0", 1);
        assert_eq!(format(&bundle, "Page", Some(&one)), "1 ページ");
        assert_eq!(format(&bundle, "Alias", Some(&one)), "1 ページ");
        assert_eq!(format(&bundle, "Only", None), "English only");
        assert_eq!(format(&bundle, "Menu", None), "Settings");
    }

    #[test]
    fn conflicting_identifiers_are_reported() {
        let Err(errors) = assemble(
            "en".parse().unwrap(),
            Layers {
                english: resource("A = one\nA = two\n"),
                own: None,
                shared: resource("A = three\n"),
            },
        ) else {
            panic!("conflicting identifiers assemble");
        };
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(
            assemble(
                "en".parse().unwrap(),
                Layers {
                    english: resource("A = one\n"),
                    own: None,
                    shared: resource("B = { A }\n"),
                },
            )
            .is_ok()
        );
    }
}
