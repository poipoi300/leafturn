//! How NeeView resource keys and text map onto Fluent.
//!
//! Shared by the runtime and by `xtask restext2ftl`, so a key converts to the
//! same identifier on both sides.

use std::borrow::Cow;

use fluent_bundle::{FluentArgs, FluentValue};

/// The Fluent function that strips menu decoration, NeeView's `@#Key`.
pub const MENU_TEXT: &str = "MENU_TEXT";

/// Prefix of a key that starts with `_`, which Fluent identifiers cannot.
const UNDERSCORE_PREFIX: &str = "nv";

/// The Fluent message identifier of a NeeView resource key.
///
/// `.` becomes `-`, and a key starting with `_` (`_ScriptManual.S1`) gets the
/// prefix `nv` (`nv_ScriptManual-S1`). `None` when the key is empty, holds a
/// character outside NeeView's `[A-Za-z0-9_.-]`, or starts with anything but
/// a letter or `_`. The case pattern of a `Key:Pattern` line is not part of
/// the key.
#[must_use]
pub fn message_id(key: &str) -> Option<String> {
    let first = key.chars().next()?;
    let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
    if !(first.is_ascii_alphabetic() || first == '_') || !key.chars().all(valid) {
        return None;
    }
    let body = key.replace('.', "-");
    Some(if first == '_' {
        format!("{UNDERSCORE_PREFIX}{body}")
    } else {
        body
    })
}

/// The Fluent variable that stands for NeeView's `{index}` placeholder.
#[must_use]
pub fn arg_name(index: usize) -> String {
    format!("arg{index}")
}

/// Positional values as the `$arg0`, `$arg1`, … variables of a converted message.
#[must_use]
pub fn positional<'a>(values: &[FluentValue<'a>]) -> FluentArgs<'a> {
    values
        .iter()
        .enumerate()
        .map(|(index, value)| (arg_name(index), value.clone()))
        .collect()
}

/// `text` without NeeView's menu decoration: access keys written `(_X)` or
/// `_`, and the `...` of an item that opens a dialog.
///
/// This is `TextResourceReplacer`'s `\(_[A-Z]\)|\.\.\.|_`, tried in that order
/// at each position, so `_Settings...` reads `Settings` and
/// `設定(_S)...` reads `設定`.
#[must_use]
pub fn menu_text(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let bytes = rest.as_bytes();
        let decoration = if bytes.len() >= 4
            && bytes.starts_with(b"(_")
            && bytes[2].is_ascii_uppercase()
            && bytes[3] == b')'
        {
            4
        } else if rest.starts_with("...") {
            3
        } else if c == '_' {
            1
        } else {
            plain.push(c);
            c.len_utf8()
        };
        rest = &rest[decoration..];
    }
    plain
}

/// [`MENU_TEXT`] as a Fluent function: one string in, the plain text out.
pub(crate) fn menu_text_function<'a>(
    positional: &[FluentValue<'a>],
    _named: &FluentArgs,
) -> FluentValue<'a> {
    match positional {
        [FluentValue::String(text)] => FluentValue::String(Cow::Owned(menu_text(text))),
        _ => FluentValue::Error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_map_to_fluent_identifiers() {
        assert_eq!(
            message_id("BookConfig.ContentsSpace").as_deref(),
            Some("BookConfig-ContentsSpace")
        );
        assert_eq!(
            message_id("_ScriptManual.S1.P2").as_deref(),
            Some("nv_ScriptManual-S1-P2")
        );
        assert_eq!(
            message_id("_SearchManual.S22-1").as_deref(),
            Some("nv_SearchManual-S22-1")
        );
        assert_eq!(
            message_id("Key._Uppercase").as_deref(),
            Some("Key-_Uppercase")
        );
        assert_eq!(message_id("Word"), Some("Word".to_owned()));
        for invalid in ["", "1Key", ".Key", "-Key", "Key:1", "Key Name", "Kéy"] {
            assert_eq!(message_id(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn positional_values_become_numbered_arguments() {
        let args = positional(&[FluentValue::from("a"), FluentValue::from(2)]);
        assert_eq!(arg_name(1), "arg1");
        assert_eq!(args.get("arg0"), Some(&FluentValue::from("a")));
        assert_eq!(args.get("arg1"), Some(&FluentValue::from(2)));
        assert_eq!(args.iter().count(), 2);
    }

    #[test]
    fn menu_decoration_is_removed_in_upstream_order() {
        assert_eq!(menu_text("_Settings..."), "Settings");
        assert_eq!(menu_text("設定(_S)..."), "設定");
        assert_eq!(menu_text("Open in Nee_View"), "Open in NeeView");
        assert_eq!(menu_text("NeeView で開く(_V)"), "NeeView で開く");
        // A lower-case access key is not upstream's `(_X)`: only `_` goes.
        assert_eq!(menu_text("(_v)"), "(v)");
        assert_eq!(menu_text("(_"), "(");
        assert_eq!(menu_text("a....b"), "a.b");
        assert_eq!(menu_text("plain"), "plain");
    }

    #[test]
    fn the_fluent_function_takes_exactly_one_string() {
        let named = FluentArgs::new();
        assert_eq!(
            menu_text_function(&[FluentValue::from("_Option")], &named),
            FluentValue::from("Option")
        );
        // `FluentValue::Error` is equal to nothing, itself included.
        assert!(matches!(
            menu_text_function(&[], &named),
            FluentValue::Error
        ));
        assert!(matches!(
            menu_text_function(&[FluentValue::from(1)], &named),
            FluentValue::Error
        ));
    }
}
