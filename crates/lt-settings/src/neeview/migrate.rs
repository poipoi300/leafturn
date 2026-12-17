//! Version steps for `UserSetting.json`, applied before the migrated settings
//! and bindings are staged.
//!
//! Each step is the corresponding block of `UserSettingValidator.Validate`
//! (`NeeView/SaveData/UserSettingValidator.cs`, 46.3), with the same version
//! thresholds. This is where a property the file omits gets a value that
//! differs from the 46.3 default because the file is older. Steps that
//! rebuild panel layouts, drag-action parameters, effect layers or font
//! scales are not implemented; their inputs stay in the document and are
//! reported by the schema check.

use serde_json::{Map, Value, json};

use super::commands::{CommandParameter, default_parameter, split_clone, wire_type_fault};
use super::format::FormatVersion;
use super::report::{Report, Why};
use super::schema::{JsonAccess, NullForward, Schema};
use super::source::USER_SETTING;

const RENAMES_38: [(&str, &str); 3] = [
    ("TogglePermitFileCommand", "TogglePermitFile"),
    ("FocusPrevAppCommand", "FocusPrevApp"),
    ("FocusNextAppCommand", "FocusNextApp"),
];
const RENAMES_39: [(&str, &str); 6] = [
    ("ToggleVisiblePagemarkList", "ToggleVisiblePlaylist"),
    ("TogglePagemark", "TogglePlaylistMark"),
    ("PrevPagemark", "PrevPlaylistItem"),
    ("NextPagemark", "NextPlaylistItem"),
    ("PrevPagemarkInBook", "PrevPlaylistItemInBook"),
    ("NextPagemarkInBook", "NextPlaylistItemInBook"),
];
const RENAMES_46: [(&str, &str); 3] = [
    ("AutoScrollOn", "ToggleAutoScroll"),
    ("ToggleVisibleThumbnailList", "ToggleVisibleFilmStrip"),
    ("ToggleHideThumbnailList", "ToggleHideFilmStrip"),
];
/// `$Name` placeholders that became `{Name}` in 46.0, by config path.
const PLACEHOLDERS_46: [(&str, &[&str]); 3] = [
    ("System.FileManagerFileArgs", &["File"]),
    ("System.FileManagerFolderArgs", &["File"]),
    (
        "Information.MapProgramFormat",
        &["LatDeg", "LonDeg", "Lat", "Lon"],
    ),
];
const TITLE_FORMATS: [&str; 6] = [
    "WindowTitle.WindowTitleFormat1",
    "WindowTitle.WindowTitleFormat2",
    "WindowTitle.WindowTitleFormatMedia",
    "PageTitle.PageTitleFormat1",
    "PageTitle.PageTitleFormat2",
    "PageTitle.PageTitleFormatMedia",
];
/// `TitleStringValidator._replaceList`, in upstream order: longer keys first.
const TITLE_PLACEHOLDERS: [(&str, &str); 24] = [
    ("$Book", "{Book}"),
    ("$PageMax", "{PageMax}"),
    ("$PageL", "{PageL}"),
    ("$PageR", "{PageR}"),
    ("$Page", "{Page}{Part: (#)}"),
    ("$FullPathL", "{FullPathL:/ > }"),
    ("$FullPathR", "{FullPathR:/ > }"),
    ("$FullPath", "{FullPath:/ > }"),
    ("$FullNameL", "{EntryPathL:/ > }"),
    ("$FullNameR", "{EntryPathR:/ > }"),
    ("$FullName", "{EntryPath:/ > }"),
    ("$NameL", "{NameL}"),
    ("$NameR", "{NameR}"),
    ("$Name", "{Name}"),
    ("$SizeExL", "{SizeL}{BitsL: x #}"),
    ("$SizeExR", "{SizeR}{BitsR: x #}"),
    ("$SizeEx", "{Size}{Bits: x #}"),
    ("$SizeL", "{SizeL}"),
    ("$SizeR", "{SizeR}"),
    ("$Size", "{Size}"),
    ("$ViewScale", "{ViewScale:#%}"),
    ("$ScaleL", "{ScaleL:#%}"),
    ("$ScaleR", "{ScaleR:#%}"),
    ("$Scale", "{Scale:#%}"),
];

/// A `UserSetting.json` document being brought up to 46.3.
struct Document<'a> {
    root: &'a mut Map<String, Value>,
    schema: &'a Schema,
}

impl Document<'_> {
    fn config(&self, path: &str) -> Option<&Value> {
        path.split('.')
            .try_fold(self.root.get("Config")?, |value, name| value.get(name))
    }

    /// The value the file holds, or the schema default it implies.
    fn config_or_default(&self, path: &str) -> Value {
        self.config(path)
            .cloned()
            .or_else(|| {
                self.schema
                    .config
                    .get(path)
                    .map(|property| property.value.default.clone())
            })
            .unwrap_or(Value::Null)
    }

    /// Sets a config value, creating missing sections. A section the file
    /// gives as something other than an object is left alone; the schema
    /// check reports it.
    fn set_config(&mut self, path: &str, value: Value) {
        let (parents, name) = path
            .rsplit_once('.')
            .map_or(("", path), |(parents, name)| (parents, name));
        let mut object = self.root.entry("Config").or_insert_with(|| json!({}));
        for parent in parents.split('.').filter(|parent| !parent.is_empty()) {
            let Some(section) = object.as_object_mut() else {
                return;
            };
            object = section.entry(parent).or_insert_with(|| json!({}));
        }
        if let Some(section) = object.as_object_mut() {
            section.insert(name.to_owned(), value);
        }
    }

    fn take_config(&mut self, path: &str) -> Option<Value> {
        let (parents, name) = path.rsplit_once('.')?;
        let parent = parents
            .split('.')
            .try_fold(self.root.get_mut("Config")?, |value, name| {
                value.get_mut(name)
            })?;
        parent.as_object_mut()?.shift_remove(name)
    }

    fn rewrite_config_text(&mut self, path: &str, rewrite: impl Fn(&str) -> String) {
        if let Some(rewritten) = self.config(path).and_then(Value::as_str).map(rewrite) {
            self.set_config(path, Value::from(rewritten));
        }
    }

    fn commands(&mut self) -> Option<&mut Map<String, Value>> {
        self.root.get_mut("Commands")?.as_object_mut()
    }

    /// `CommandNameValidator.ValidateRename`: clones keep their number and an
    /// existing entry under the new name wins.
    fn rename_commands(&mut self, renames: &[(&str, &str)]) {
        let Some(commands) = self.commands() else {
            return;
        };
        for &(old, new) in renames {
            let matching: Vec<String> = commands
                .keys()
                .filter(|name| split_clone(name).is_some_and(|(base, _)| base == old))
                .cloned()
                .collect();
            for name in matching {
                let Some(memento) = commands.shift_remove(&name) else {
                    continue;
                };
                let renamed = match split_clone(&name) {
                    Some((_, number)) if number != 0 => format!("{new}:{number}"),
                    _ => new.to_owned(),
                };
                commands.entry(renamed).or_insert(memento);
            }
        }
    }

    /// The complete, untrimmed memento of a built-in command.
    fn full_memento(&self, name: &str, shortcut: &str) -> Option<Value> {
        let command = self.schema.commands.get(name)?;
        let mut memento = json!({
            "ShortCutKey": shortcut,
            "TouchGesture": command.touch,
            "MouseGesture": command.mouse_gesture,
            "IsShowMessage": command.show_message,
        });
        // A command that shares another's parameter restores none of its own.
        if let Some(parameter) = command
            .parameter
            .as_deref()
            .filter(|_| command.share.is_none())
            .and_then(|parameter| default_parameter(self.schema, parameter))
        {
            memento["Parameter"] = parameter;
        }
        Some(memento)
    }

    fn shortcut_in_use(&self, gesture: &str) -> bool {
        self.root
            .get("Commands")
            .and_then(Value::as_object)
            .is_some_and(|commands| {
                commands.values().any(|memento| {
                    memento
                        .get("ShortCutKey")
                        .and_then(Value::as_str)
                        .is_some_and(|keys| keys.split(',').any(|key| key == gesture))
                })
            })
    }

    /// `ResolveCommandShortCutKeyConflicts`: a command new in this version
    /// joins a complete command table with whichever of its default
    /// shortcuts are still free.
    fn add_new_command(&mut self, name: &str) {
        let Some(default_shortcut) = self
            .schema
            .commands
            .get(name)
            .map(|command| command.shortcut.clone())
        else {
            return;
        };
        if default_shortcut.is_empty()
            || self
                .commands()
                .is_none_or(|commands| commands.contains_key(name))
        {
            return;
        }
        let free: Vec<&str> = default_shortcut
            .split(',')
            .filter(|gesture| !self.shortcut_in_use(gesture))
            .collect();
        let Some(memento) = self.full_memento(name, &free.join(",")) else {
            return;
        };
        if let Some(commands) = self.commands() {
            commands.insert(name.to_owned(), memento);
        }
    }

    /// The properties of a command's parameter when it is of the given type,
    /// in either spelling: `{"$type": <discriminator>, …}` or the older
    /// `{"Type": <class>, "Value": {…}}`. Upstream's steps test the type the
    /// same way before touching the parameter.
    fn parameter_properties(
        &mut self,
        command: &str,
        discriminator: &str,
    ) -> Option<&mut Map<String, Value>> {
        let class = self
            .schema
            .parameters
            .get(discriminator)
            .map(|parameter| parameter.class.clone());
        let parameter = self
            .commands()?
            .get_mut(command)?
            .get_mut("Parameter")?
            .as_object_mut()?;
        let tag = |name: &str| {
            parameter
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        if let Some(found) = tag("$type") {
            return (found == discriminator).then_some(parameter);
        }
        if class.is_some() && tag("Type") == class {
            return parameter.get_mut("Value")?.as_object_mut();
        }
        None
    }

    fn migrate_export_image_as(&mut self, report: &mut Report) {
        let schema = self.schema;
        let Some(memento) = self
            .commands()
            .and_then(|commands| commands.get_mut("ExportImageAs"))
            .and_then(Value::as_object_mut)
        else {
            return;
        };
        let Some(value) = memento.get("Parameter") else {
            return;
        };
        let Ok(Some(parameter)) = CommandParameter::read(value, schema) else {
            return;
        };
        if parameter.discriminator != "ExportImageAs" {
            return;
        }

        // Validate() copies the old parameter object's two backing properties,
        // including their initial values when the converter left them unset.
        let mut settings = [
            ("ExportFolder", Value::from("")),
            ("QualityLevel", Value::from(0)),
        ];
        for (name, value) in parameter.members() {
            let why = match parameter.readable_property(name) {
                Ok(_) => {
                    if let Some((_, setting)) =
                        settings.iter_mut().find(|(key, _)| *key == name.as_str())
                        && !value.is_null()
                    {
                        *setting = value.clone();
                    }
                    continue;
                }
                Err(why) => why,
            };
            report.unmapped(
                USER_SETTING,
                format!("Commands.ExportImageAs.Parameter.{name}"),
                value,
                why,
            );
        }
        memento.shift_remove("Parameter");
        for (name, value) in settings {
            let path = format!("Book.ExportImageParameter.{name}");
            // NeeView reads the destination settings before Validate() can
            // replace them. Keep the diagnostic even when migration writes
            // the replacement for the remaining report pass.
            if let Some(current) = self.config(&path)
                && let Some(property) = schema.config.get(&path)
                && let Some(why) = wire_type_fault(current, &property.value, schema)
            {
                report.unmapped(USER_SETTING, format!("Config.{path}"), current, why);
            }
            self.set_config(&path, value);
        }
    }
}

/// Retired boolean properties whose setter picks a member of the successor's
/// enumeration: (retired, successor, member for `true`, member for `false`).
/// `SystemConfig.IsNaturalSortEnabled` in `NeeView/Config/SystemConfig.cs`.
const CONVERTING_FORWARDS: [(&str, &str, &str, &str); 1] = [(
    "System.IsNaturalSortEnabled",
    "System.StringComparerType",
    "Natural",
    "Native",
)];

/// How a retired property's value reaches its successor.
#[derive(Clone, Copy)]
enum Forward {
    /// Unchanged, with the setter's own treatment of `null`.
    Plain(NullForward),
    /// A boolean choosing between two members of the successor's enumeration.
    Flag { on: &'static str, off: &'static str },
}

/// Folds every retired property whose setter hands its value on unchanged
/// into the successor, whatever the file's version: `WindowTittle` into
/// `WindowTitle`, for instance. Those setters run as the file is read, so
/// when both spellings are present the later one in the file replaces the
/// earlier one whole. A retired property whose setter converts the value is
/// folded only when its conversion is listed in [`CONVERTING_FORWARDS`];
/// every other one stays in the document and is reported by the schema check.
fn fold_aliases(document: &mut Document<'_>, report: &mut Report) {
    let schema = document.schema;
    let plain = schema.config.iter().filter_map(|(path, property)| {
        let retired = property.obsolete.as_ref()?;
        let (target, on_null) = (retired.forwards_to.as_ref()?, retired.forwards_null?);
        let successor = match path.rsplit_once('.') {
            Some((parents, _)) => format!("{parents}.{target}"),
            None => target.clone(),
        };
        // A JSON-only twin may name the script-facing property it shares its
        // JSON name with; that one converts, so it is not a forward.
        let forwards = property.json != JsonAccess::None
            && successor != *path
            && schema.config.contains_key(&successor);
        forwards.then_some((path.clone(), successor, Forward::Plain(on_null)))
    });
    let converting = CONVERTING_FORWARDS
        .iter()
        .map(|&(retired, successor, on, off)| {
            (
                retired.to_owned(),
                successor.to_owned(),
                Forward::Flag { on, off },
            )
        });
    let forwards: Vec<_> = plain.chain(converting).collect();

    for (retired_path, successor_path, forward) in forwards {
        let (parents, name) = retired_path
            .rsplit_once('.')
            .map_or(("", retired_path.as_str()), |(parents, name)| {
                (parents, name)
            });
        let successor = successor_path
            .rsplit_once('.')
            .map_or(successor_path.as_str(), |(_, name)| name);
        let Some(parent) = parents
            .split('.')
            .filter(|parent| !parent.is_empty())
            .try_fold(document.root.get_mut("Config"), |value, parent| {
                value.map(|value| value.get_mut(parent))
            })
            .flatten()
            .and_then(Value::as_object_mut)
        else {
            continue;
        };
        let position = |key: &str| parent.keys().position(|candidate| candidate == key);
        let (Some(retired_at), successor_at) = (position(name), position(successor)) else {
            continue;
        };
        // `None`: the successor falls back to its default, which in a file
        // of differences means it is absent.
        let forwarded = match (forward, parent.get(name)) {
            (Forward::Plain(NullForward::Keep), Some(Value::Null)) => {
                parent.shift_remove(name);
                continue;
            }
            (Forward::Plain(NullForward::Default), Some(Value::Null)) => None,
            (Forward::Plain(_), Some(value)) => Some(value.clone()),
            (Forward::Flag { on, off }, Some(Value::Bool(flag))) => {
                Some(Value::from(if *flag { on } else { off }))
            }
            // Not a boolean: upstream would refuse the file; the reader reports it.
            _ => continue,
        };
        parent.shift_remove(name);
        let retired_last = successor_at.is_some_and(|successor_at| retired_at > successor_at);
        let mut disagree = || {
            report.conflict(
                USER_SETTING,
                format!("Config.{successor_path}"),
                format!("also written as {name}; the one later in the file is kept, as NeeView reads in file order"),
            );
        };
        let Some(forwarded) = forwarded else {
            // The successor is carried as raw JSON, so what a reset leaves
            // cannot be compared with what the file wrote: writing it at
            // all beside the reset is reported.
            if successor_at.is_some() {
                disagree();
            }
            if retired_last {
                parent.shift_remove(successor);
            }
            continue;
        };
        let Some(current) = parent.get(successor) else {
            parent.insert(successor.to_owned(), forwarded);
            continue;
        };
        if *current != forwarded {
            disagree();
        }
        if retired_last {
            parent.insert(successor.to_owned(), forwarded);
        }
    }
}

/// Applies every step the file's version calls for.
pub(crate) fn migrate(
    root: &mut Map<String, Value>,
    format: &FormatVersion,
    schema: &Schema,
    report: &mut Report,
) {
    let mut document = Document { root, schema };
    fold_aliases(&mut document, report);

    if format.before(38, 0, 0) {
        document.rename_commands(&RENAMES_38);
    }
    if format.before(39, 0, 0) {
        document.rewrite_config_text("System.Language", |language| match language {
            "English" => "en".to_owned(),
            "Japanese" => "ja".to_owned(),
            other => other.to_owned(),
        });
        document.rewrite_config_text("BookSetting.SortMode", |mode| match mode {
            "FileName" => "Entry".to_owned(),
            "FileNameDescending" => "EntryDescending".to_owned(),
            other => other.to_owned(),
        });
        document.rename_commands(&RENAMES_39);
    }
    if format.before(40, 0, 0) {
        document.rewrite_config_text("System.Language", |language| match language {
            "zh-TW" => "zh-Hant".to_owned(),
            "zh-CN" => "zh-Hans".to_owned(),
            other => other.to_owned(),
        });
        let wheel = document.config_or_default("Command.IsReversePageMoveWheel");
        document.set_config("Command.IsReversePageMoveHorizontalWheel", wheel);
        let floating_unbound = document
            .commands()
            .and_then(|commands| commands.get("ToggleMainViewFloating"))
            .filter(|memento| memento.is_object())
            .is_some_and(|memento| {
                memento
                    .get("ShortCutKey")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .is_empty()
            });
        if floating_unbound
            && !document.shortcut_in_use("F12")
            && let Some(memento) = document
                .commands()
                .and_then(|commands| commands.get_mut("ToggleMainViewFloating"))
                .and_then(Value::as_object_mut)
        {
            memento.insert("ShortCutKey".to_owned(), Value::from("F12"));
        }
    }
    if format.before(40, 3, 0)
        && !format.before(40, 0, 0)
        && document.config_or_default("Book.IsInsertDummyPage") == Value::Bool(true)
    {
        document.set_config("Book.IsInsertDummyFirstPage", Value::Bool(true));
        document.set_config("Book.IsInsertDummyLastPage", Value::Bool(true));
    }
    if format.before(40, 5, 0) && document.commands().is_some() {
        if format.before(40, 0, 0) {
            let default_shortcut = schema
                .commands
                .get("TogglePageModeReverse")
                .map(|command| command.shortcut.clone());
            let reset = default_shortcut
                .and_then(|shortcut| document.full_memento("TogglePageModeReverse", &shortcut));
            if let (Some(reset), Some(commands)) = (reset, document.commands()) {
                commands.insert("TogglePageModeReverse".to_owned(), reset);
            }
        } else if let Some(commands) = document.commands() {
            for name in ["TogglePageMode", "TogglePageModeReverse"] {
                if let Some(memento) = commands.get_mut(name).and_then(Value::as_object_mut) {
                    if let Some(parameter) =
                        memento.get("Parameter").filter(|value| !value.is_null())
                    {
                        if !matches!(CommandParameter::read(parameter, schema), Ok(None)) {
                            continue;
                        }
                        report.unmapped(
                            USER_SETTING,
                            format!("Commands.{name}.Parameter"),
                            parameter,
                            Why::ParameterMismatch,
                        );
                    }
                    memento.insert(
                        "Parameter".to_owned(),
                        json!({ "$type": "TogglePageMode", "IsLoop": false }),
                    );
                }
            }
        }
    }
    if format.before(41, 0, 0) {
        document.add_new_command("ToggleAutoScroll");
    }
    // The copy policies lived on the `CopyFile` parameter. Upstream copies
    // both whenever that parameter is present, so a policy the old file
    // omitted arrives as the enumeration's first member, not as the 46.3
    // default.
    if format.before(42, 0, 6)
        && document
            .parameter_properties("CopyFile", "CopyFile")
            .is_some()
    {
        for (legacy, target) in [
            ("ArchivePolicy", "System.ArchiveCopyPolicy"),
            ("TextCopyPolicy", "System.TextCopyPolicy"),
        ] {
            let moved = document
                .parameter_properties("CopyFile", "CopyFile")
                .and_then(|properties| properties.shift_remove(legacy));
            let first_member = schema
                .config
                .get(target)
                .and_then(|property| property.value.enumeration.as_deref())
                .and_then(|enumeration| schema.enum_zero(enumeration))
                .map(Value::from);
            if let Some(policy) = moved.or(first_member) {
                document.set_config(target, policy);
            }
        }
    }
    if format.before(43, 0, 3661) {
        document.add_new_command("CutFile");
    }
    if format.before(45, 0, 3973)
        && let Some(visible) = document
            .take_config("Panels.IsVisibleItemsCount")
            .filter(Value::is_boolean)
    {
        for section in ["Bookshelf", "Bookmark", "PageList", "History"] {
            document.set_config(&format!("{section}.IsVisibleItemsCount"), visible.clone());
        }
    }
    if format.up_to(46, 0, 4065) {
        for (path, names) in PLACEHOLDERS_46 {
            document.rewrite_config_text(path, |text| {
                names.iter().fold(text.to_owned(), |text, name| {
                    text.replace(&format!("${name}"), &format!("{{{name}}}"))
                })
            });
        }
        for path in TITLE_FORMATS {
            document.rewrite_config_text(path, |text| {
                TITLE_PLACEHOLDERS
                    .iter()
                    .fold(text.to_owned(), |text, (old, new)| text.replace(old, new))
            });
        }
        if let Some(properties) =
            document.parameter_properties("OpenExternalApp", "OpenExternalApp")
        {
            for (name, placeholders) in [
                ("Command", &["NeeView"][..]),
                ("Parameter", &["File", "Uri"][..]),
            ] {
                if let Some(text) = properties.get(name).and_then(Value::as_str) {
                    let rewritten = placeholders.iter().fold(text.to_owned(), |text, key| {
                        text.replace(&format!("${key}"), &format!("{{{key}}}"))
                    });
                    properties.insert(name.to_owned(), Value::from(rewritten));
                }
            }
        }
        document.migrate_export_image_as(report);
    }
    if format.up_to(46, 0, 4134) {
        let hide = document.config_or_default("Slider.IsHidePageSliderInAutoHideMode");
        document.set_config("FilmStrip.IsHideFilmStripInAutoHideMode", hide);
        document.rename_commands(&RENAMES_46);
    }
    if format.up_to(46, 0, 4209) {
        let hide = document.config_or_default("Window.IsAutoHideInFullScreen");
        document.set_config("Window.IsAutoHideInFullDesktop", hide);
        if let Some(text_visible) = document
            .config_or_default("Panels.ThumbnailItemProfile.IsTextVisible")
            .as_bool()
        {
            document.set_config(
                "Panels.ThumbnailItemProfile.IsIconOverlay",
                Value::Bool(!text_visible),
            );
        }
        document.add_new_command("ToggleFullDesktop");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::neeview::schema::testing::mini;

    fn migrated(version: &str, mut document: Value) -> Value {
        let format = FormatVersion::parse(&format!("NeeView/{version}")).unwrap();
        migrate(
            document.as_object_mut().unwrap(),
            &format,
            &mini(),
            &mut Report::default(),
        );
        document
    }

    #[test]
    fn a_current_file_is_left_alone() {
        let document = json!({
            "Config": { "System": { "Language": "English" }, "Panels": { "IsVisibleItemsCount": true } },
            "Commands": { "AutoScrollOn": {}, "CopyFile": { "Parameter": { "$type": "CopyFile", "ArchivePolicy": "SendArchivePath" } } }
        });
        assert_eq!(migrated("46.3.0", document.clone()), document);
    }

    #[test]
    fn retired_command_names_are_renamed_and_clones_keep_their_number() {
        let document = migrated(
            "37.1.0",
            json!({ "Commands": {
                "TogglePermitFileCommand": { "ShortCutKey": "P" },
                "ToggleVisiblePagemarkList": { "ShortCutKey": "M" },
                "ToggleVisiblePlaylist": { "ShortCutKey": "kept" },
                "NextPagemark:2": {}
            }}),
        );
        let commands = document["Commands"].as_object().unwrap();
        assert_eq!(commands["TogglePermitFile"]["ShortCutKey"], "P");
        assert_eq!(commands["ToggleVisiblePlaylist"]["ShortCutKey"], "kept");
        assert!(commands.contains_key("NextPlaylistItem:2"));
        assert!(!commands.contains_key("ToggleVisiblePagemarkList"));

        let renamed_in_46 = migrated(
            "45.3.0",
            json!({ "Commands": { "AutoScrollOn": { "ShortCutKey": "A" } } }),
        );
        assert_eq!(
            renamed_in_46["Commands"]["ToggleAutoScroll"]["ShortCutKey"],
            "A"
        );
        assert_eq!(renamed_in_46["Commands"].get("AutoScrollOn"), None);
    }

    #[test]
    fn pre_39_language_names_and_file_name_order_are_converted() {
        let document = migrated(
            "38.3.0",
            json!({ "Config": { "System": { "Language": "Japanese" }, "BookSetting": { "SortMode": "FileNameDescending" } } }),
        );
        assert_eq!(document["Config"]["System"]["Language"], "ja");
        assert_eq!(
            document["Config"]["BookSetting"]["SortMode"],
            "EntryDescending"
        );

        let english = migrated(
            "38.3.0",
            json!({ "Config": { "System": { "Language": "English" }, "BookSetting": { "SortMode": "FileName" } } }),
        );
        assert_eq!(english["Config"]["System"]["Language"], "en");
        assert_eq!(english["Config"]["BookSetting"]["SortMode"], "Entry");

        let other = migrated(
            "38.3.0",
            json!({ "Config": { "System": { "Language": "fr" }, "BookSetting": { "SortMode": "Size" } } }),
        );
        assert_eq!(other["Config"]["System"]["Language"], "fr");
        assert_eq!(other["Config"]["BookSetting"]["SortMode"], "Size");
    }

    #[test]
    fn pre_40_files_get_chinese_tags_the_wheel_flag_and_f12() {
        let document = migrated(
            "39.5.0",
            json!({
                "Config": { "System": { "Language": "zh-TW" }, "Command": { "IsReversePageMoveWheel": true } },
                "Commands": { "ToggleMainViewFloating": { "ShortCutKey": "" }, "TogglePageModeReverse": { "ShortCutKey": "X" } }
            }),
        );
        assert_eq!(document["Config"]["System"]["Language"], "zh-Hant");
        assert_eq!(
            document["Config"]["Command"]["IsReversePageMoveHorizontalWheel"],
            true
        );
        assert_eq!(
            document["Commands"]["ToggleMainViewFloating"]["ShortCutKey"],
            "F12"
        );
        assert_eq!(
            document["Commands"]["TogglePageModeReverse"],
            json!({ "ShortCutKey": "", "TouchGesture": "", "MouseGesture": "", "IsShowMessage": true })
        );

        let simplified = migrated(
            "39.5.0",
            json!({ "Config": { "System": { "Language": "zh-CN" } } }),
        );
        assert_eq!(simplified["Config"]["System"]["Language"], "zh-Hans");
        assert_eq!(
            simplified["Config"]["Command"]["IsReversePageMoveHorizontalWheel"],
            false
        );

        let taken = migrated(
            "39.5.0",
            json!({ "Commands": { "ToggleMainViewFloating": { "ShortCutKey": "" }, "CopyFile": { "ShortCutKey": "Ctrl+C,F12" } } }),
        );
        assert_eq!(
            taken["Commands"]["ToggleMainViewFloating"]["ShortCutKey"],
            ""
        );
    }

    #[test]
    fn dummy_page_flags_follow_the_40_0_to_40_2_meaning() {
        let on = migrated(
            "40.2.0",
            json!({ "Config": { "Book": { "IsInsertDummyPage": true } } }),
        );
        assert_eq!(on["Config"]["Book"]["IsInsertDummyFirstPage"], true);
        assert_eq!(on["Config"]["Book"]["IsInsertDummyLastPage"], true);
        let older = migrated(
            "39.5.0",
            json!({ "Config": { "Book": { "IsInsertDummyPage": true } } }),
        );
        assert_eq!(older["Config"]["Book"].get("IsInsertDummyFirstPage"), None);
        let off = migrated("40.2.0", json!({ "Config": { "Book": {} } }));
        assert_eq!(off["Config"]["Book"].get("IsInsertDummyFirstPage"), None);
    }

    #[test]
    fn page_mode_toggles_without_parameter_stop_looping_in_40_0_to_40_4() {
        let document = migrated(
            "40.4.0",
            json!({ "Commands": {
                "TogglePageMode": { "ShortCutKey": "T" },
                "TogglePageModeReverse": { "Parameter": { "$type": "TogglePageMode", "IsLoop": true } }
            }}),
        );
        assert_eq!(
            document["Commands"]["TogglePageMode"]["Parameter"],
            json!({ "$type": "TogglePageMode", "IsLoop": false })
        );
        assert_eq!(
            document["Commands"]["TogglePageModeReverse"]["Parameter"]["IsLoop"],
            true
        );
    }

    #[test]
    fn commands_added_later_join_a_complete_table_with_their_free_shortcuts() {
        let document = migrated(
            "40.8.0",
            json!({ "Commands": { "NextPage": { "ShortCutKey": "Left,MiddleClick" }, "CopyFile": { "ShortCutKey": "Ctrl+C" } } }),
        );
        let commands = document["Commands"].as_object().unwrap();
        assert_eq!(commands["ToggleAutoScroll"]["ShortCutKey"], "");
        assert_eq!(
            commands["ToggleAutoScroll"]["Parameter"],
            json!({ "$type": "Toggle", "ToggleMode": "Toggle" })
        );
        assert_eq!(commands["CutFile"]["ShortCutKey"], "Ctrl+X");
        assert_eq!(commands["ToggleFullDesktop"]["ShortCutKey"], "Shift+F11");

        let present = migrated(
            "40.8.0",
            json!({ "Commands": { "CutFile": { "ShortCutKey": "Mine" } } }),
        );
        assert_eq!(present["Commands"]["CutFile"]["ShortCutKey"], "Mine");
        let trimmed = migrated("40.8.0", json!({ "Config": {} }));
        assert_eq!(trimmed.get("Commands"), None);
    }

    #[test]
    fn copy_policies_move_from_the_command_parameter_to_the_system_section() {
        let document = migrated(
            "41.3.0",
            json!({ "Commands": { "CopyFile": { "Parameter": {
                "Type": "CopyFileCommandParameter",
                "Value": { "ArchivePolicy": "SendArchivePath", "TextCopyPolicy": "OriginalPath", "MultiPagePolicy": "Once" }
            }}}}),
        );
        assert_eq!(
            document["Config"]["System"]["ArchiveCopyPolicy"],
            "SendArchivePath"
        );
        assert_eq!(
            document["Config"]["System"]["TextCopyPolicy"],
            "OriginalPath"
        );
        assert_eq!(
            document["Commands"]["CopyFile"]["Parameter"]["Value"],
            json!({ "MultiPagePolicy": "Once" })
        );
    }

    #[test]
    fn the_shared_item_count_flag_fans_out_to_each_panel() {
        let document = migrated(
            "44.1.0",
            json!({ "Config": { "Panels": { "IsVisibleItemsCount": true, "Layout": null } } }),
        );
        for section in ["Bookshelf", "Bookmark", "PageList", "History"] {
            assert_eq!(document["Config"][section]["IsVisibleItemsCount"], true);
        }
        assert_eq!(document["Config"]["Panels"], json!({ "Layout": null }));
    }

    #[test]
    fn dollar_placeholders_become_braces_up_to_46_alpha_1() {
        let document = migrated(
            "45.3.0",
            json!({
                "Config": {
                    "System": { "FileManagerFileArgs": "/select,\"$File\"" },
                    "Information": { "MapProgramFormat": "https://maps/?q=$Lat,$Lon&d=$LatDeg" },
                    "WindowTitle": { "WindowTitleFormat1": "$Book ($Page / $PageMax) - $FullName $SizeEx $ViewScale" }
                },
                "Commands": {
                    "OpenExternalApp": { "Parameter": { "$type": "OpenExternalApp", "Command": "$NeeView", "Parameter": "\"$File\" $Uri" } }
                }
            }),
        );
        let config = &document["Config"];
        assert_eq!(
            config["System"]["FileManagerFileArgs"],
            "/select,\"{File}\""
        );
        assert_eq!(
            config["Information"]["MapProgramFormat"],
            "https://maps/?q={Lat},{Lon}&d={LatDeg}"
        );
        assert_eq!(
            config["WindowTitle"]["WindowTitleFormat1"],
            "{Book} ({Page}{Part: (#)} / {PageMax}) - {EntryPath:/ > } {Size}{Bits: x #} {ViewScale:#%}"
        );
        assert_eq!(
            document["Commands"]["OpenExternalApp"]["Parameter"]["Command"],
            "{NeeView}"
        );
        assert_eq!(
            document["Commands"]["OpenExternalApp"]["Parameter"]["Parameter"],
            "\"{File}\" {Uri}"
        );
    }

    #[test]
    fn hide_flags_copy_to_their_46_counterparts() {
        let document = migrated(
            "46.0.4100",
            json!({ "Config": {
                "Slider": { "IsHidePageSliderInAutoHideMode": false },
                "Window": { "IsAutoHideInFullScreen": false },
                "Panels": { "ThumbnailItemProfile": { "IsTextVisible": true } }
            }}),
        );
        assert_eq!(
            document["Config"]["FilmStrip"]["IsHideFilmStripInAutoHideMode"],
            false
        );
        assert_eq!(
            document["Config"]["Window"]["IsAutoHideInFullDesktop"],
            false
        );
        assert_eq!(
            document["Config"]["Panels"]["ThumbnailItemProfile"]["IsIconOverlay"],
            false
        );

        let later = migrated(
            "46.0.4209",
            json!({ "Config": { "Slider": { "IsHidePageSliderInAutoHideMode": false } } }),
        );
        assert_eq!(later["Config"].get("FilmStrip"), None);
        assert_eq!(later["Config"]["Window"]["IsAutoHideInFullDesktop"], true);
    }

    #[test]
    fn a_retired_spelling_replaces_or_yields_to_its_successor_by_file_order() {
        let mut report = Report::default();
        let format = FormatVersion::parse("NeeView/46.3.0").unwrap();
        let fold = |mut document: Value, report: &mut Report| {
            migrate(document.as_object_mut().unwrap(), &format, &mini(), report);
            document
        };

        let only_retired = fold(
            json!({ "Config": { "WindowTittle": { "WindowTitleFormat1": "old" } } }),
            &mut report,
        );
        assert_eq!(
            only_retired["Config"],
            json!({ "WindowTitle": { "WindowTitleFormat1": "old" } })
        );
        assert!(report.conflicts.is_empty());

        let retired_last = fold(
            json!({ "Config": { "WindowTitle": { "WindowTitleFormat1": "new" }, "WindowTittle": { "WindowTitleFormat1": "old" } } }),
            &mut report,
        );
        assert_eq!(
            retired_last["Config"],
            json!({ "WindowTitle": { "WindowTitleFormat1": "old" } })
        );
        let retired_first = fold(
            json!({ "Config": { "WindowTittle": { "WindowTitleFormat1": "old" }, "WindowTitle": { "WindowTitleFormat1": "new" } } }),
            &mut report,
        );
        assert_eq!(
            retired_first["Config"],
            json!({ "WindowTitle": { "WindowTitleFormat1": "new" } })
        );
        assert_eq!(report.conflicts.len(), 2);
        assert_eq!(report.conflicts[0].at, "Config.WindowTitle");

        let same = fold(
            json!({ "Config": { "WindowTittle": { "WindowTitleFormat1": "x" }, "WindowTitle": { "WindowTitleFormat1": "x" } } }),
            &mut report,
        );
        assert_eq!(
            same["Config"],
            json!({ "WindowTitle": { "WindowTitleFormat1": "x" } })
        );
        assert_eq!(report.conflicts.len(), 2);

        // Null follows the setter: a guarded one keeps the successor, a
        // coalescing one resets it, a bare one passes null on.
        let kept = fold(
            json!({ "Config": { "WindowTitle": { "WindowTitleFormat1": "new" }, "WindowTittle": null } }),
            &mut report,
        );
        assert_eq!(
            kept["Config"],
            json!({ "WindowTitle": { "WindowTitleFormat1": "new" } })
        );
        let reset = fold(
            json!({ "Config": { "System": { "DestinationFolderCollection": [1], "DestinationFodlerCollection": null } } }),
            &mut report,
        );
        assert_eq!(reset["Config"]["System"], json!({}));
        assert_eq!(
            report.conflicts.len(),
            3,
            "the reset disagrees with the list"
        );
        let reset_then_set = fold(
            json!({ "Config": { "System": { "DestinationFodlerCollection": null, "DestinationFolderCollection": [1] } } }),
            &mut report,
        );
        assert_eq!(
            reset_then_set["Config"]["System"],
            json!({ "DestinationFolderCollection": [1] })
        );
        assert_eq!(report.conflicts.len(), 4, "in either order");
        assert_eq!(
            (
                report.conflicts[3].at.as_str(),
                report.conflicts[3].detail.as_str()
            ),
            (
                "Config.System.DestinationFolderCollection",
                "also written as DestinationFodlerCollection; the one later in the file is kept, as NeeView reads in file order"
            )
        );
        let alone = fold(
            json!({ "Config": { "System": { "DestinationFodlerCollection": null } } }),
            &mut report,
        );
        assert_eq!(alone["Config"]["System"], json!({}));
        assert_eq!(
            report.conflicts.len(),
            4,
            "a reset of nothing is no conflict"
        );
        // Whatever the successor holds, it does not vanish unreported.
        let odd = fold(
            json!({ "Config": { "System": { "DestinationFolderCollection": {}, "DestinationFodlerCollection": null } } }),
            &mut report,
        );
        assert_eq!(odd["Config"]["System"], json!({}));
        assert_eq!(report.conflicts.len(), 5);
        let passed_on = fold(
            json!({ "Config": { "Book": { "TerminalSuond": null, "TerminalSound": "a.wav" } } }),
            &mut report,
        );
        assert_eq!(
            passed_on["Config"]["Book"],
            json!({ "TerminalSound": "a.wav" })
        );
        let passed_on_last = fold(
            json!({ "Config": { "Book": { "TerminalSound": "a.wav", "TerminalSuond": null } } }),
            &mut report,
        );
        assert_eq!(
            passed_on_last["Config"]["Book"],
            json!({ "TerminalSound": null })
        );
        assert_eq!(report.conflicts.len(), 7);

        // A setter that does not hand the value on is not a forward; the value stays for the reader to report.
        let mismatched = fold(
            json!({ "Config": { "View": { "IsLimitMove": false } } }),
            &mut report,
        );
        assert_eq!(
            mismatched["Config"]["View"],
            json!({ "IsLimitMove": false })
        );
        let absent_parent = fold(json!({ "Config": { "View": 3 } }), &mut report);
        assert_eq!(absent_parent["Config"]["View"], json!(3));
    }

    #[test]
    fn copy_policies_an_old_file_omitted_arrive_as_the_first_enumeration_member() {
        let typed = migrated(
            "41.3.0",
            json!({ "Commands": { "CopyFile": { "Parameter": { "$type": "CopyFile", "TextCopyPolicy": "OriginalPath" } } } }),
        );
        assert_eq!(typed["Config"]["System"]["ArchiveCopyPolicy"], "None");
        assert_eq!(typed["Config"]["System"]["TextCopyPolicy"], "OriginalPath");

        // Upstream moves the policies only out of a `CopyFile` parameter.
        for foreign in [
            json!({ "$type": "Reversible", "ArchivePolicy": "SendArchivePath" }),
            json!({ "Type": "ReversibleCommandParameter", "Value": { "ArchivePolicy": "SendArchivePath" } }),
            json!({ "ArchivePolicy": "SendArchivePath" }),
        ] {
            let other_type = migrated(
                "41.3.0",
                json!({
                    "Config": { "System": { "ArchiveCopyPolicy": "SendArchiveFile" } },
                    "Commands": { "CopyFile": { "Parameter": foreign } }
                }),
            );
            assert_eq!(
                other_type["Config"]["System"],
                json!({ "ArchiveCopyPolicy": "SendArchiveFile" })
            );
        }

        let without_parameter = migrated("41.3.0", json!({ "Commands": { "CopyFile": {} } }));
        assert_eq!(without_parameter["Config"].get("System"), None);
    }

    #[test]
    fn forwarding_setters_run_for_typo_and_converting_properties() {
        let document = migrated(
            "46.3.0",
            json!({ "Config": { "System": {
                "IsHiddenFileVisibled": true,
                "IsNaturalSortEnabled": true
            }}}),
        );
        assert_eq!(
            document["Config"]["System"],
            json!({ "IsHiddenFileVisible": true, "StringComparerType": "Natural" })
        );
        let plain = migrated(
            "46.3.0",
            json!({ "Config": { "System": { "IsNaturalSortEnabled": false } } }),
        );
        assert_eq!(plain["Config"]["System"]["StringComparerType"], "Native");
        // The JSON twin of a converting property names that property itself.
        let own_name = migrated(
            "46.3.0",
            json!({ "Config": { "View": { "ViewOrigin": "Center" } } }),
        );
        assert_eq!(
            own_name["Config"]["View"],
            json!({ "ViewOrigin": "Center" })
        );
        let odd = migrated(
            "46.3.0",
            json!({ "Config": { "System": { "IsNaturalSortEnabled": "yes" } } }),
        );
        assert_eq!(
            odd["Config"]["System"],
            json!({ "IsNaturalSortEnabled": "yes" })
        );
    }

    #[test]
    fn values_of_the_wrong_shape_are_left_for_the_reader_instead_of_panicking() {
        let document = json!({
            "Config": { "Command": 7, "Book": [], "Window": null, "Slider": "x", "Panels": { "IsVisibleItemsCount": true, "ThumbnailItemProfile": 3 }, "Bookshelf": 1 },
            "Commands": { "ToggleMainViewFloating": 5, "TogglePageMode": "x", "TogglePageModeReverse": [], "CopyFile": { "Parameter": 9 } }
        });
        for version in ["37.0.0", "39.5.0", "40.2.0", "44.1.0", "46.0.4100"] {
            let migrated = migrated(version, document.clone());
            assert_eq!(migrated["Config"]["Command"], 7, "{version}");
            assert_eq!(migrated["Config"]["Bookshelf"], 1, "{version}");
        }
        let scalar_config = migrated("39.5.0", json!({ "Config": 3, "Commands": 4 }));
        assert_eq!(scalar_config, json!({ "Config": 3, "Commands": 4 }));
    }
}
