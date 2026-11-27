//! The user-edited configuration files: `settings.toml`, `keymap.toml` and
//! JSON or JSON5 theme sets.
//!
//! Each parser must refuse what it cannot read with a typed error. What it
//! accepts must survive being written back: the settings and keymap writers
//! produce documents their readers turn into the same values, which is what
//! keeps a hand-edited file stable across saves. Parsing twice gives the same
//! result, so no answer depends on hash iteration order.

use lt_settings::native::NativeSettings;
use lt_theme::ThemeSet;

use crate::Verdict;

pub(crate) fn settings(data: &[u8]) -> Verdict {
    let Ok(text) = std::str::from_utf8(data) else {
        return Verdict::Rejected;
    };
    let Ok(settings) = NativeSettings::from_toml(text) else {
        return Verdict::Rejected;
    };
    assert_eq!(
        NativeSettings::from_toml(text).ok().as_ref(),
        Some(&settings),
        "settings parse differently twice"
    );
    let saved = settings
        .to_toml()
        .expect("settings that were read can be saved");
    let reread = NativeSettings::from_toml(&saved).expect("saved settings read back");
    assert_eq!(reread, settings, "settings changed in a save:\n{saved}");
    Verdict::Accepted
}

pub(crate) fn keymap(data: &[u8]) -> Verdict {
    let Ok(text) = std::str::from_utf8(data) else {
        return Verdict::Rejected;
    };
    let Ok(overrides) = lt_input::keymap_file::decode(text) else {
        return Verdict::Rejected;
    };
    assert_eq!(
        lt_input::keymap_file::decode(text).as_ref(),
        Ok(&overrides),
        "keymap parses differently twice"
    );
    // A keymap the writer refuses (a parameter it cannot spell, a repeated
    // trigger) stays a typed error; one it writes must read back unchanged.
    if let Ok(saved) = lt_input::keymap_file::encode(&overrides) {
        let reread = lt_input::keymap_file::decode(&saved).expect("a saved keymap reads back");
        assert_eq!(reread, overrides, "the keymap changed in a save:\n{saved}");
    }
    Verdict::Accepted
}

pub(crate) fn theme(data: &[u8]) -> Verdict {
    let Ok(set) = ThemeSet::load(data) else {
        return Verdict::Rejected;
    };
    assert_eq!(
        set.variants().len(),
        set.source()["themes"].as_array().map_or(0, Vec::len)
    );
    let again = ThemeSet::load(data).expect("a theme set loads twice");
    assert_eq!(
        again.variants(),
        set.variants(),
        "the theme set resolves differently twice"
    );
    // Plain JSON of the parsed source is a theme set with the same variants.
    let json = set.source().to_string();
    let reread = ThemeSet::load(json.as_bytes()).expect("the source as JSON loads");
    assert_eq!(
        reread.variants(),
        set.variants(),
        "the theme changed as plain JSON"
    );
    Verdict::Accepted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_that_is_not_utf8_is_refused() {
        assert_eq!(settings(b"\xff"), Verdict::Rejected);
        assert_eq!(keymap(b"\xff"), Verdict::Rejected);
        assert_eq!(theme(b"\xff"), Verdict::Rejected);
    }

    #[test]
    fn minimal_documents_are_read_and_written_back() {
        assert_eq!(settings(b"schema_version = 1\n"), Verdict::Accepted);
        assert_eq!(keymap(b"schema_version = 1\n"), Verdict::Accepted);
        assert_eq!(settings(b"schema_version = 2\n"), Verdict::Rejected);
        assert_eq!(keymap(b"schema_version = 2\n"), Verdict::Rejected);
    }
}
