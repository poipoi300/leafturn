//! `restext2ftl`: NeeView's `.restext` languages as the Fluent bundles of
//! `lt-i18n`.
//!
//! Each of the nine language files and `shared.restext` becomes one `.ftl`
//! file under [`LOCALES_DIR`], with upstream's provenance and MIT notice in
//! its header. The conversion is checked before anything is written: every
//! file parses, the bundles assemble as the runtime assembles them, and every
//! key of every language renders exactly the text NeeView's own lookup
//! produces ([`upstream::Upstream`]), case variants included.

pub mod ftl;
pub mod restext;
pub mod upstream;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use fluent_bundle::{FluentArgs, FluentResource, FluentValue};
use fluent_syntax::{ast, parser};
use lt_i18n::bundle::{self, Bundle, Layers};
use lt_i18n::{Language, message_id};

use crate::ledger::generate::{COMMIT, REPOSITORY, VERSION};
use restext::Table;
use upstream::{MODIFIER_PREFIX, Upstream, modifier_default, reference_name};

/// Upstream's language files, relative to the reference checkout.
pub const LANGUAGES_DIR: &str = "NeeView/Languages";
/// The generated bundles, relative to the workspace root.
pub const LOCALES_DIR: &str = "crates/lt-i18n/locales";
/// The shared aliases' bundle, relative to the workspace root.
pub const SHARED_PATH: &str = "crates/lt-i18n/locales/neeview-shared.ftl";
/// The prefix of WPF key display names, which NeeView computes when a
/// language does not name a key.
const KEY_PREFIX: &str = "Key.";

/// The bundle of `language`, relative to the workspace root.
#[must_use]
pub fn language_path(language: Language) -> String {
    format!("{LOCALES_DIR}/{}/neeview.ftl", language.code())
}

/// Why a conversion failed.
#[derive(Debug, thiserror::Error)]
pub enum ConvertError {
    /// A reference file could not be read.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// The language files are not the nine this converter knows.
    #[error("{LANGUAGES_DIR} holds {found:?}; the converter knows {expected:?}")]
    Languages {
        /// The `.restext` stems found.
        found: Vec<String>,
        /// The stems expected.
        expected: Vec<String>,
    },
    /// A key has characters no Fluent identifier can carry.
    #[error("`{0}` has no Fluent identifier")]
    InvalidKey(String),
    /// Two keys map to one identifier.
    #[error("`{first}` and `{second}` both become `{id}`")]
    Collision {
        /// One key.
        first: String,
        /// The other key.
        second: String,
        /// The shared identifier.
        id: String,
    },
    /// The text uses something the converter does not translate.
    #[error("`{key}`: unsupported {what}")]
    Unsupported {
        /// The key.
        key: String,
        /// What is unsupported.
        what: String,
    },
    /// The licence file carries no copyright line.
    #[error("no `Copyright` line in LICENSE.md")]
    Copyright,
    /// A generated file does not parse or the bundles do not assemble.
    #[error("{path}: {errors}")]
    Invalid {
        /// The generated file.
        path: String,
        /// What went wrong.
        errors: String,
    },
    /// Converted messages render differently from NeeView's text.
    #[error("{} message(s) render differently from NeeView:\n{}", .0.len(), .0.join("\n"))]
    Mismatch(Vec<String>),
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> ConvertError + '_ {
    move |source| ConvertError::Io {
        path: path.display().to_string(),
        source,
    }
}

/// What the converter reads from a reference checkout.
#[derive(Clone, Debug)]
pub struct Reference {
    /// Each language's `.restext`, in [`Language::ALL`] order.
    pub languages: Vec<String>,
    /// `shared.restext`.
    pub shared: String,
    /// `LICENSE.md`.
    pub license: String,
}

impl Reference {
    /// Reads the checkout at `root`, which must hold exactly the nine
    /// languages and `shared.restext`.
    ///
    /// # Errors
    ///
    /// Fails when a file cannot be read or upstream added or removed a language.
    pub fn load(root: &Path) -> Result<Self, ConvertError> {
        let directory = root.join(LANGUAGES_DIR);
        let mut found = Vec::new();
        for entry in fs::read_dir(&directory).map_err(io(&directory))? {
            let name = entry.map_err(io(&directory))?.file_name();
            if let Some(stem) = name.to_string_lossy().strip_suffix(".restext") {
                found.push(stem.to_owned());
            }
        }
        found.sort();
        let mut expected: Vec<String> = Language::ALL
            .iter()
            .map(|language| language.code().to_owned())
            .chain(["shared".to_owned()])
            .collect();
        expected.sort();
        if found != expected {
            return Err(ConvertError::Languages { found, expected });
        }
        let read = |path: &Path| fs::read_to_string(path).map_err(io(path));
        Ok(Self {
            languages: Language::ALL
                .iter()
                .map(|language| read(&directory.join(format!("{}.restext", language.code()))))
                .collect::<Result<_, _>>()?,
            shared: read(&directory.join("shared.restext"))?,
            license: read(&root.join("LICENSE.md"))?,
        })
    }
}

/// One generated file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    /// Path relative to the workspace root.
    pub path: String,
    /// Contents.
    pub text: String,
    /// How many messages it defines.
    pub messages: usize,
}

/// The parsed reference, with what the converter adds and leaves out.
struct Tables {
    /// English, then built-in modifier key names upstream computes.
    english: Table,
    /// Modifier key names added to English, in order.
    synthesized: Vec<String>,
    /// Each language but English, in [`Language::ALL`] order after English.
    own: Vec<Table>,
    /// Shared aliases without the ones that embed upstream files.
    shared: Table,
    /// Shared keys left out because they embed an upstream file (`@[path]`).
    embedded: Vec<String>,
}

impl Tables {
    fn parse(reference: &Reference) -> Result<Self, ConvertError> {
        let mut english = restext::parse(&reference.languages[0]);
        let own: Vec<Table> = reference.languages[1..]
            .iter()
            .map(|source| restext::parse(source))
            .collect();
        let mut shared = restext::parse(&reference.shared);
        let embedded = shared.retain(|_, item| !item.text.starts_with("@["));
        let all = || {
            std::iter::once(&english)
                .chain(&own)
                .chain([&shared])
                .flat_map(Table::iter)
                .flat_map(|(key, item)| {
                    std::iter::once(&item.text)
                        .chain(item.cases.iter().map(|(_, text)| text))
                        .map(move |text| (key, text))
                })
        };
        let mut synthesized = BTreeSet::new();
        for (key, text) in all() {
            if text.contains("@[") {
                return Err(ConvertError::Unsupported {
                    key: key.to_owned(),
                    what: "embedded file outside a whole shared value".to_owned(),
                });
            }
            if key.ends_with("._Uppercase") {
                return Err(ConvertError::Unsupported {
                    key: key.to_owned(),
                    what: "upper-case input names".to_owned(),
                });
            }
            for name in references(text) {
                let defined = english.get(name).is_some() || shared.get(name).is_some();
                if defined {
                    continue;
                }
                if name.starts_with(MODIFIER_PREFIX) && modifier_default(name).is_some() {
                    synthesized.insert(name.to_owned());
                } else if name.starts_with(KEY_PREFIX) {
                    return Err(ConvertError::Unsupported {
                        key: key.to_owned(),
                        what: format!("reference to `{name}`, a key name English does not define"),
                    });
                }
            }
        }
        let synthesized: Vec<String> = synthesized.into_iter().collect();
        let mut source = String::new();
        for name in &synthesized {
            let display = modifier_default(name).expect("only built-in names are synthesized");
            writeln!(source, "{name}={display}").expect("writing to a String cannot fail");
        }
        for (key, item) in restext::parse(&source).iter() {
            english.add_item(key, item.clone());
        }
        Ok(Self {
            english,
            synthesized,
            own,
            shared,
            embedded,
        })
    }

    fn own(&self, language: Language) -> Option<&Table> {
        let position = Language::ALL
            .iter()
            .position(|candidate| *candidate == language)?;
        position.checked_sub(1).map(|index| &self.own[index])
    }

    /// Every key, with its Fluent identifier, refusing keys that have none
    /// and identifiers two keys share.
    fn identifiers(&self) -> Result<HashMap<String, String>, ConvertError> {
        let mut by_id: HashMap<String, String> = HashMap::new();
        let mut ids = HashMap::new();
        let tables = std::iter::once(&self.english)
            .chain(&self.own)
            .chain([&self.shared]);
        for (key, _) in tables.flat_map(Table::iter) {
            if ids.contains_key(key) {
                continue;
            }
            let id = message_id(key).ok_or_else(|| ConvertError::InvalidKey(key.to_owned()))?;
            if let Some(first) = by_id.insert(id.clone(), key.to_owned()) {
                return Err(ConvertError::Collision {
                    first,
                    second: key.to_owned(),
                    id,
                });
            }
            ids.insert(key.to_owned(), id);
        }
        Ok(ids)
    }
}

/// The keys `text` references with `@Key` or `@#Key`.
fn references(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices('@').filter_map(|(at, _)| {
        reference_name(&text[at + 1..]).map(|name| name.strip_prefix('#').unwrap_or(name))
    })
}

/// Converts the reference into the bundles, checked against upstream's
/// lookup, English first and the shared aliases last.
///
/// # Errors
///
/// Fails when a key or text cannot be converted, the licence has no
/// copyright line, or a converted message renders differently from NeeView.
pub fn convert(reference: &Reference) -> Result<Vec<Output>, ConvertError> {
    let license = license_lines(&reference.license)?;
    let tables = Tables::parse(reference)?;
    tables.identifiers()?;
    let base: HashSet<String> = tables
        .english
        .iter()
        .chain(tables.shared.iter())
        .map(|(key, _)| key.to_owned())
        .collect();
    let mut outputs = Vec::new();
    for language in Language::ALL {
        let table = tables.own(language).unwrap_or(&tables.english);
        let mut known = base.clone();
        known.extend(table.iter().map(|(key, _)| key.to_owned()));
        let mut notes = vec![format!(
            "Converted from {LANGUAGES_DIR}/{}.restext.",
            language.code()
        )];
        if language == Language::English && !tables.synthesized.is_empty() {
            notes.push(format!(
                "The last {} message(s) are NeeView's built-in modifier key names \
                 (NeeView/InputGesture/ModifierKeysExtensions.cs), which upstream text references.",
                tables.synthesized.len()
            ));
        }
        let title = format!(
            "NeeView {VERSION} interface text in {} ({}).",
            language.english_name(),
            language.code()
        );
        outputs.push(render_file(
            language_path(language),
            &title,
            &notes,
            &license,
            table,
            &known,
        )?);
    }
    let notes = vec![
        format!(
            "Converted from {LANGUAGES_DIR}/shared.restext and added to every language's bundle."
        ),
        format!(
            "Left out: {} entries that embed upstream script files (`@[path]`): {}.",
            tables.embedded.len(),
            tables.embedded.join(", ")
        ),
    ];
    outputs.push(render_file(
        SHARED_PATH.to_owned(),
        &format!("NeeView {VERSION} language-neutral text."),
        &notes,
        &license,
        &tables.shared,
        &base,
    )?);
    verify(&outputs, &tables)?;
    Ok(outputs)
}

/// The licence as comment lines, after checking it names its copyright holder.
fn license_lines(license: &str) -> Result<Vec<&str>, ConvertError> {
    if !license.lines().any(|line| line.starts_with("Copyright")) {
        return Err(ConvertError::Copyright);
    }
    Ok(license.trim_end().lines().map(str::trim_end).collect())
}

fn render_file(
    path: String,
    title: &str,
    notes: &[String],
    license: &[&str],
    table: &Table,
    known: &HashSet<String>,
) -> Result<Output, ConvertError> {
    let mut text = String::new();
    let mut comment = |line: &str| {
        if line.is_empty() {
            text.push_str("###\n");
        } else {
            writeln!(text, "### {line}").expect("writing to a String cannot fail");
        }
    };
    comment(title);
    comment("");
    comment("Generated by `cargo run -p xtask -- restext2ftl`; change the converter in");
    comment("xtask/src/i18n/, not this file.");
    comment(&format!("Source: {REPOSITORY} at commit {COMMIT}."));
    for note in notes {
        comment(note);
    }
    comment("`{0}` and `{1}` are `$arg0` and `$arg1`, `@Key` is a message reference and");
    comment("`@#Key` is `MENU_TEXT(Key)`; crates/lt-i18n/src/lib.rs describes the mapping.");
    comment("");
    for line in license {
        comment(line);
    }
    text.push('\n');
    for (key, item) in table.iter() {
        text.push_str(&ftl::message(key, item, known)?);
    }
    Ok(Output {
        path,
        text,
        messages: table.len(),
    })
}

/// Parses every output, assembles each language's bundle as the runtime does
/// and renders every key against [`Upstream`].
fn verify(outputs: &[Output], tables: &Tables) -> Result<(), ConvertError> {
    let mut resources = BTreeMap::new();
    for output in outputs {
        let invalid = |errors: String| ConvertError::Invalid {
            path: output.path.clone(),
            errors,
        };
        let parsed = parser::parse(output.text.as_str())
            .map_err(|(_, errors)| invalid(format!("{errors:?}")))?;
        let messages = parsed
            .body
            .iter()
            .filter(|entry| matches!(entry, ast::Entry::Message(_)))
            .count();
        if messages != output.messages {
            return Err(invalid(format!(
                "{messages} messages parse, {} were written",
                output.messages
            )));
        }
        let resource = FluentResource::try_new(output.text.clone())
            .map_err(|(_, errors)| invalid(format!("{errors:?}")))?;
        resources.insert(output.path.as_str(), resource);
    }
    let english = &resources[language_path(Language::English).as_str()];
    let shared = &resources[SHARED_PATH];
    let mut mismatches = Vec::new();
    for language in Language::ALL {
        let path = language_path(language);
        let own = (language != Language::English).then(|| &resources[path.as_str()]);
        let bundle = bundle::assemble(
            language.identifier(),
            Layers {
                english,
                own,
                shared,
            },
        )
        .map_err(|errors| ConvertError::Invalid {
            path: path.clone(),
            errors: format!("{errors:?}"),
        })?;
        let own_table = tables.own(language);
        let upstream = Upstream::new(&tables.english, own_table, &tables.shared);
        let keys: BTreeSet<&str> = std::iter::once(&tables.english)
            .chain(own_table)
            .chain([&tables.shared])
            .flat_map(Table::iter)
            .map(|(key, _)| key)
            .collect();
        for key in keys {
            compare(&bundle, &upstream, language, key, &mut mismatches);
        }
    }
    if mismatches.is_empty() {
        Ok(())
    } else {
        Err(ConvertError::Mismatch(mismatches))
    }
}

/// Renders `key` in the bundle and upstream: its text with the placeholders
/// left as `{0}` and `{1}`, and each case variant with its number as `{0}`.
fn compare(
    bundle: &Bundle<&FluentResource>,
    upstream: &Upstream,
    language: Language,
    key: &str,
    mismatches: &mut Vec<String>,
) {
    let mut check = |expected: Option<String>, argument: FluentValue<'static>, variant: &str| {
        let mut args = FluentArgs::new();
        args.set("arg0", argument);
        args.set("arg1", "{1}");
        let actual = format(bundle, key, &args);
        if expected.as_ref() != Some(&actual) {
            mismatches.push(format!(
                "{} `{key}`{variant}: NeeView {expected:?}, Fluent {actual:?}",
                language.code()
            ));
        }
    };
    check(upstream.text(key), FluentValue::from("{0}"), "");
    for pattern in upstream.patterns(key) {
        let number: u32 = pattern.parse().expect("converted patterns are numbers");
        let expected = upstream
            .case_text(key, &pattern)
            .map(|text| text.replace("{0}", &pattern));
        check(expected, FluentValue::from(number), &format!(":{pattern}"));
    }
}

fn format(bundle: &Bundle<&FluentResource>, key: &str, args: &FluentArgs) -> String {
    let Some(pattern) = message_id(key)
        .and_then(|id| bundle.get_message(&id))
        .and_then(|message| message.value())
    else {
        return "<no message>".to_owned();
    };
    let mut errors = Vec::new();
    let text = bundle.format_pattern(pattern, Some(args), &mut errors);
    if errors.is_empty() {
        text.into_owned()
    } else {
        format!("<{errors:?}> {text}")
    }
}

/// Writes the bundles under `root`.
///
/// # Errors
///
/// Fails when a file cannot be written.
pub fn write(root: &Path, outputs: &[Output]) -> Result<(), ConvertError> {
    for output in outputs {
        let path = root.join(&output.path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io(parent))?;
        }
        fs::write(&path, &output.text).map_err(io(&path))?;
    }
    Ok(())
}

/// The `.ftl` files under [`LOCALES_DIR`] the converter does not produce.
///
/// # Errors
///
/// Fails when the directory cannot be listed.
pub fn extra_files(root: &Path, outputs: &[Output]) -> Result<Vec<String>, ConvertError> {
    let produced: HashSet<&str> = outputs.iter().map(|output| output.path.as_str()).collect();
    let mut extra = Vec::new();
    let mut pending = vec![root.join(LOCALES_DIR)];
    while let Some(directory) = pending.pop() {
        if !directory.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&directory).map_err(io(&directory))? {
            let path = entry.map_err(io(&directory))?.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "ftl") {
                let relative = path
                    .strip_prefix(root)
                    .expect("listed below the root")
                    .to_string_lossy()
                    .replace('\\', "/");
                if !produced.contains(relative.as_str()) {
                    extra.push(relative);
                }
            }
        }
    }
    extra.sort();
    Ok(extra)
}

#[cfg(test)]
pub(crate) mod tests;
