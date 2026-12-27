//! Per-user Open With and Default Apps registration.

use std::collections::BTreeMap;
use std::io;

use super::{DocumentType, catalog};

#[cfg(windows)]
#[path = "windows_registry.rs"]
mod registry;

#[cfg(windows)]
pub use registry::CurrentUserRegistry;

const APPLICATIONS_PREFIX: &str = r"Software\Classes\Applications";
const CAPABILITIES: &str = r"Software\Leafturn\Capabilities";
const REGISTERED_APPLICATIONS: &str = r"Software\RegisteredApplications";
const OPEN_COMMAND: &str = r"shell\open\command";

pub(super) fn validate_registry_key(key: &str) -> io::Result<()> {
    if key.is_empty()
        || key.contains('\0')
        || key.starts_with('\\')
        || key.ends_with('\\')
        || key
            .split('\\')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid registry key",
        ));
    }
    Ok(())
}

fn validate_registry_name(name: &str) -> io::Result<()> {
    if name.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in registry string",
        ));
    }
    Ok(())
}

fn validate_windows_executable(executable: &str) -> io::Result<&str> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an absolute Windows executable path",
        )
    };
    if executable.contains('"')
        || executable.chars().any(char::is_control)
        || executable.ends_with(['\\', '/'])
    {
        return Err(invalid());
    }
    let (rest, min_segments) = if let Some(after_unc) = executable.strip_prefix(r"\\") {
        (after_unc, 3)
    } else if matches!(
        executable.as_bytes(),
        [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic()
    ) {
        (&executable[3..], 1)
    } else {
        return Err(invalid());
    };
    let mut count = 0usize;
    let mut leaf = "";
    for segment in rest.split(['\\', '/']) {
        if segment.is_empty() || segment == "." || segment == ".." || segment.contains(':') {
            return Err(invalid());
        }
        count += 1;
        leaf = segment;
    }
    if count < min_segments {
        return Err(invalid());
    }
    Ok(leaf)
}

/// A value written to a registry key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryValue {
    /// UTF-16 string (REG_SZ).
    String(String),
    /// Empty, typeless marker (REG_NONE).
    None,
}

/// One write in an Open With registration plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryEntry {
    /// Key relative to HKEY_CURRENT_USER.
    pub key: String,
    /// Value name. An empty name means the key's default value.
    pub name: String,
    /// Data to write.
    pub value: RegistryValue,
}

/// Registry operations within HKEY_CURRENT_USER. Deletions of missing
/// values and keys succeed so registration and removal can be retried.
pub trait RegistryStore {
    /// Get one value, if present.
    fn read_value(&self, key: &str, name: &str) -> io::Result<Option<RegistryValue>>;
    /// Create a key as needed and write one value.
    fn set_value(&mut self, key: &str, name: &str, value: &RegistryValue) -> io::Result<()>;
    /// Remove one value from a shared key.
    fn delete_value(&mut self, key: &str, name: &str) -> io::Result<()>;
    /// Remove an application-owned key, including any subkeys.
    fn delete_tree(&mut self, key: &str) -> io::Result<()>;
    /// Tell the current user's shell to refresh its association cache.
    fn associations_changed(&mut self) {}
}

/// In-memory current-user registry for testing or previewing a plan. Keys
/// and names are case-insensitive for the ASCII association paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryRegistryStore {
    values: BTreeMap<(String, String), RegistryValue>,
}

impl RegistryStore for MemoryRegistryStore {
    fn read_value(&self, key: &str, name: &str) -> io::Result<Option<RegistryValue>> {
        validate_registry_key(key)?;
        validate_registry_name(name)?;
        Ok(self
            .values
            .get(&(key.to_ascii_lowercase(), name.to_ascii_lowercase()))
            .cloned())
    }

    fn set_value(&mut self, key: &str, name: &str, value: &RegistryValue) -> io::Result<()> {
        validate_registry_key(key)?;
        validate_registry_name(name)?;
        if let RegistryValue::String(text) = value {
            validate_registry_name(text)?;
        }
        self.values.insert(
            (key.to_ascii_lowercase(), name.to_ascii_lowercase()),
            value.clone(),
        );
        Ok(())
    }

    fn delete_value(&mut self, key: &str, name: &str) -> io::Result<()> {
        validate_registry_key(key)?;
        validate_registry_name(name)?;
        self.values
            .remove(&(key.to_ascii_lowercase(), name.to_ascii_lowercase()));
        Ok(())
    }

    fn delete_tree(&mut self, key: &str) -> io::Result<()> {
        validate_registry_key(key)?;
        let root = key.to_ascii_lowercase();
        let prefix = format!(r"{root}\");
        self.values
            .retain(|(key, _), _| key != &root && !key.starts_with(&prefix));
        Ok(())
    }
}

/// A deterministic set of writes offering Leafturn as a handler in Open
/// With and in Default Apps. The user's active defaults are left alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsRegistrationPlan {
    entries: Vec<RegistryEntry>,
    owned_keys: Vec<String>,
    shared_start: usize,
}

impl WindowsRegistrationPlan {
    /// Build the plan for an installed Leafturn executable. Supply a fully
    /// qualified Windows path to the installed file.
    pub fn new(executable: &str) -> io::Result<Self> {
        Self::for_document_types(executable, catalog())
    }

    /// Build a plan for the document types supported by this distribution.
    pub fn for_document_types<'a>(
        executable: &str,
        documents: impl IntoIterator<Item = &'a DocumentType>,
    ) -> io::Result<Self> {
        // The shell extracts argv[0] as a pathname. Literal quotes are only
        // escapable in subsequent arguments, and cannot be in a Windows path.
        let leaf = validate_windows_executable(executable)?;
        let application = format!(r"{APPLICATIONS_PREFIX}\{leaf}");
        validate_registry_key(&application)?;
        // Percent escapes in the shell template are expanded before launch.
        let executable = quote_windows_argument(&executable.replace('%', "%%"))?;
        let command = format!(r#"{executable} -- "%1""#);
        let mut entries = Vec::new();
        let mut owned_keys = vec![application.clone(), CAPABILITIES.to_owned()];
        let mut add = |key: String, name: &str, value: &str| {
            entries.push(RegistryEntry {
                key,
                name: name.to_owned(),
                value: RegistryValue::String(value.to_owned()),
            });
        };
        add(application.clone(), "FriendlyAppName", "Leafturn");
        add(format!(r"{application}\{OPEN_COMMAND}"), "", &command);
        add(CAPABILITIES.to_owned(), "ApplicationName", "Leafturn");
        add(
            CAPABILITIES.to_owned(),
            "ApplicationDescription",
            "Read image folders, comic archives and books",
        );
        let file_associations = format!(r"{CAPABILITIES}\FileAssociations");
        let supported_types = format!(r"{application}\SupportedTypes");
        let mut shared_entries = Vec::new();
        for document in documents {
            let Some(prog_id) = document.windows_prog_id else {
                continue;
            };
            let key = format!(r"Software\Classes\{prog_id}");
            add(key.clone(), "", document.description);
            add(key.clone(), "FriendlyTypeName", document.description);
            add(format!(r"{key}\{OPEN_COMMAND}"), "", &command);
            owned_keys.push(key);
            for extension in document.extensions {
                let dotted = format!(".{extension}");
                add(supported_types.clone(), &dotted, "");
                add(file_associations.clone(), &dotted, prog_id);
                shared_entries.push(RegistryEntry {
                    key: format!(r"Software\Classes\{dotted}\OpenWithProgids"),
                    name: prog_id.to_owned(),
                    value: RegistryValue::None,
                });
            }
        }
        // Advertise the handlers after their commands and capabilities exist.
        let shared_start = entries.len();
        entries.extend(shared_entries);
        entries.push(RegistryEntry {
            key: REGISTERED_APPLICATIONS.to_owned(),
            name: "Leafturn".to_owned(),
            value: RegistryValue::String(CAPABILITIES.to_owned()),
        });
        Ok(Self {
            entries,
            owned_keys,
            shared_start,
        })
    }

    /// All registration writes, in application order.
    pub fn entries(&self) -> &[RegistryEntry] {
        &self.entries
    }

    /// Register Leafturn for the current user without selecting it as default.
    pub fn register_open_with(&self, store: &mut impl RegistryStore) -> io::Result<()> {
        let result = self
            .entries
            .iter()
            .try_for_each(|entry| store.set_value(&entry.key, &entry.name, &entry.value));
        store.associations_changed();
        result
    }

    /// Remove Leafturn's advertised handlers, then their application-owned keys.
    pub fn unregister_open_with(&self, store: &mut impl RegistryStore) -> io::Result<()> {
        let result = (|| {
            for entry in self.entries[self.shared_start..].iter().rev() {
                store.delete_value(&entry.key, &entry.name)?;
            }
            for key in self.owned_keys.iter().rev() {
                store.delete_tree(key)?;
            }
            Ok(())
        })();
        store.associations_changed();
        result
    }
}

/// Quote one Windows command-line argument, escaping quotes and any
/// backslashes immediately before a quote, including the closing quote.
pub fn quote_windows_argument(argument: &str) -> io::Result<String> {
    if argument.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "control character in command-line argument",
        ));
    }
    let mut quoted = String::from("\"");
    let mut backslashes = 0;
    for character in argument.chars() {
        if character == '\\' {
            backslashes += 1;
            continue;
        }
        if character == '"' {
            quoted.extend(std::iter::repeat_n('\\', backslashes + 1));
        }
        quoted.extend(std::iter::repeat_n('\\', backslashes));
        quoted.push(character);
        backslashes = 0;
    }
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    Ok(quoted)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Program Files\漫画\lt-app.exe";
    const APPLICATION: &str = r"Software\Classes\Applications\lt-app.exe";

    fn string(value: &str) -> RegistryValue {
        RegistryValue::String(value.to_owned())
    }

    #[test]
    fn the_plan_declares_each_type_and_only_uses_open_with_for_extension_keys() {
        let plan = WindowsRegistrationPlan::new(EXE).unwrap();
        assert_eq!(WindowsRegistrationPlan::new(EXE).unwrap(), plan);
        let mut store = MemoryRegistryStore::default();
        plan.register_open_with(&mut store).unwrap();

        let command = string(r#""C:\Program Files\漫画\lt-app.exe" -- "%1""#);
        assert_eq!(
            store
                .read_value(&format!(r"{APPLICATION}\{OPEN_COMMAND}"), "")
                .unwrap(),
            Some(command.clone())
        );
        for document in catalog()
            .iter()
            .filter(|document| !document.extensions.is_empty())
        {
            let prog_id = document.windows_prog_id.unwrap();
            let key = format!(r"Software\Classes\{prog_id}");
            assert_eq!(
                store
                    .read_value(&format!(r"{key}\{OPEN_COMMAND}"), "")
                    .unwrap(),
                Some(command.clone())
            );
            assert_eq!(
                store.read_value(&key, "FriendlyTypeName").unwrap(),
                Some(string(document.description))
            );
            for extension in document.extensions {
                let dotted = format!(".{extension}");
                let key = format!(r"Software\Classes\{dotted}");
                assert_eq!(store.read_value(&key, "").unwrap(), None);
                assert_eq!(
                    store
                        .read_value(&format!(r"{key}\OpenWithProgids"), prog_id)
                        .unwrap(),
                    Some(RegistryValue::None)
                );
                assert_eq!(
                    store
                        .read_value(&format!(r"{APPLICATION}\SupportedTypes"), &dotted)
                        .unwrap(),
                    Some(string(""))
                );
                assert_eq!(
                    store
                        .read_value(&format!(r"{CAPABILITIES}\FileAssociations"), &dotted)
                        .unwrap(),
                    Some(string(prog_id))
                );
            }
        }
        assert_eq!(
            store
                .read_value(REGISTERED_APPLICATIONS, "Leafturn")
                .unwrap(),
            Some(string(CAPABILITIES))
        );
        assert!(plan.entries().iter().all(|entry| {
            entry.key.starts_with(r"Software\")
                && !entry.key.contains("UserChoice")
                && (!entry.key.starts_with(r"Software\Classes\.")
                    || entry.key.ends_with(r"\OpenWithProgids") && !entry.name.is_empty())
        }));
    }

    #[test]
    fn repeated_registration_and_removal_preserve_defaults_and_other_handlers() {
        let mut store = MemoryRegistryStore::default();
        for extension in [".png", ".cbz"] {
            let key = format!(r"Software\Classes\{extension}");
            store.set_value(&key, "", &string("Other.App")).unwrap();
            store
                .set_value(
                    &format!(r"{key}\openwithprogids"),
                    "Other.App",
                    &RegistryValue::None,
                )
                .unwrap();
            let choice = format!(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{extension}\UserChoice"
            );
            store
                .set_value(&choice, "ProgId", &string("Other.App"))
                .unwrap();
            store
                .set_value(&choice, "Hash", &string("unchanged"))
                .unwrap();
        }
        store
            .set_value(
                REGISTERED_APPLICATIONS,
                "Other",
                &string(r"Software\Other\Capabilities"),
            )
            .unwrap();
        store
            .set_value(
                r"Software\Classes\Leafturn.Image.PNG.Other",
                "",
                &string("Neighbor"),
            )
            .unwrap();
        let before = store.clone();
        let plan = WindowsRegistrationPlan::new(EXE).unwrap();
        for _ in 0..2 {
            plan.register_open_with(&mut store).unwrap();
            for (key, value) in &before.values {
                assert_eq!(store.values.get(key), Some(value));
            }
        }
        for _ in 0..2 {
            plan.unregister_open_with(&mut store).unwrap();
            assert_eq!(store, before);
        }
    }

    #[test]
    fn quoting_preserves_unicode_backslashes_and_literal_quotes() {
        assert_eq!(quote_windows_argument(EXE).unwrap(), format!(r#""{EXE}""#));
        assert_eq!(quote_windows_argument(r#"a\"b\"#).unwrap(), r#""a\\\"b\\""#);
        assert_eq!(quote_windows_argument("").unwrap(), r#""""#);
        for control in ['\0', '\t', '\n', '\u{007f}'] {
            assert!(WindowsRegistrationPlan::new(&format!(r"C:\a{control}b\lt-app.exe")).is_err());
        }
        for invalid in [
            "",
            "lt-app.exe",
            r"C:lt-app.exe",
            r"C:\",
            r"C:\directory\",
            r"C:\.",
            r"C:\..",
            r"C:\a\.\lt-app.exe",
            r"C:\a\..\lt-app.exe",
            r"C:\a\\lt-app.exe",
            r"C:\a\bad:name.exe",
            r"\\server",
            r"\\server\share",
            r"\\server\share\",
            r"\\server\share\..",
            r#"C:\a"b\lt-app.exe"#,
        ] {
            assert!(
                WindowsRegistrationPlan::new(invalid).is_err(),
                "expected {invalid:?} to be rejected"
            );
        }
        let unc = WindowsRegistrationPlan::new(r"\\server\Books %1\lt-app.exe").unwrap();
        assert_eq!(
            unc.entries()[1].value,
            string(r#""\\server\Books %%1\lt-app.exe" -- "%1""#)
        );
        let portable = WindowsRegistrationPlan::new(r"D:\Portable\LeafturnPortable.exe").unwrap();
        let mut store = MemoryRegistryStore::default();
        portable.register_open_with(&mut store).unwrap();
        assert_eq!(
            store
                .read_value(
                    r"Software\Classes\Applications\LeafturnPortable.exe\shell\open\command",
                    ""
                )
                .unwrap(),
            Some(string(r#""D:\Portable\LeafturnPortable.exe" -- "%1""#))
        );
        assert_eq!(
            store
                .read_value(
                    r"Software\Classes\Applications\LeafturnPortable.exe\SupportedTypes",
                    ".cbz"
                )
                .unwrap(),
            Some(string(""))
        );
        assert_eq!(
            store
                .read_value(&format!(r"{APPLICATION}\{OPEN_COMMAND}"), "")
                .unwrap(),
            None
        );
        portable.unregister_open_with(&mut store).unwrap();
        assert_eq!(store, MemoryRegistryStore::default());
    }

    #[test]
    fn memory_registry_store_rejects_malformed_keys_and_nul_strings() {
        let mut store = MemoryRegistryStore::default();
        for bad_key in [
            "",
            r"\",
            r"\Software\Leafturn",
            r"Software\Leafturn\",
            r"Software\\Leafturn",
            r"Software\.\Leafturn",
            r"Software\..\Leafturn",
            "Software\0Leafturn",
        ] {
            assert!(store.read_value(bad_key, "").is_err());
            assert!(store.set_value(bad_key, "", &RegistryValue::None).is_err());
            assert!(store.delete_value(bad_key, "").is_err());
            assert!(store.delete_tree(bad_key).is_err());
        }
        assert!(store.read_value(CAPABILITIES, "bad\0name").is_err());
        assert!(
            store
                .set_value(CAPABILITIES, "bad\0name", &RegistryValue::None)
                .is_err()
        );
        assert!(
            store
                .set_value(CAPABILITIES, "ok", &string("bad\0value"))
                .is_err()
        );
        assert!(store.delete_value(CAPABILITIES, "bad\0name").is_err());
    }
}
