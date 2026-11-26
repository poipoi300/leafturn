//! The `Config` object of `UserSetting.json`, checked against the schema.
//!
//! NeeView writes only values that differ from its defaults
//! (`DiffJsonConverter` in `NeeView/Config/DiffJsonConverter.cs`), so an
//! absent property means "default". The reader drops properties it does not
//! know (`reader.Skip()`), which is where the unmapped report comes from.

use std::collections::BTreeMap;

use lt_core::book_setting::{BookSetting, BookSettingPolicy, PageSelectMode, SelectMode};
use lt_core::slider::{SliderDirection, SliderIndexLayout, SliderMouseWheelAction};
use serde_json::{Map, Value};

use crate::native::SliderSettings;

use super::props;
use super::report::{DeclineCategory, Report, Why};
use super::schema::{JsonAccess, Kind, Schema, ValueType};
use super::source::USER_SETTING;

/// The settings a profile changed, by NeeView config path.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StagedSettings {
    /// Explicit, valid values. Everything absent holds its 46.3 default.
    pub values: BTreeMap<String, Value>,
}

/// Checks a JSON value against a property type. `Err` carries the reason,
/// and for an unknown enumeration member also the value upstream would use.
pub(crate) fn check(
    value: &Value,
    expected: &ValueType,
    schema: &Schema,
) -> Result<(), (Why, Option<Value>)> {
    if value.is_null() {
        // .NET takes null for a reference type whatever its annotation says
        // and refuses the file only where the property is a value type.
        return match expected.kind {
            _ if expected.nullable => Ok(()),
            Kind::String | Kind::Object | Kind::Opaque => Err((Why::NullReference, None)),
            // `JsonEnumFuzzyConverter` is registered for every enumeration
            // and reads what it cannot parse, null included, as the default.
            Kind::Enum => Err(unknown_member(expected, schema)),
            Kind::Bool | Kind::Int | Kind::Double => Err((
                Why::WrongType {
                    expected: "a value, not null",
                },
                None,
            )),
        };
    }
    let wrong = |expected| Err((Why::WrongType { expected }, None));
    match expected.kind {
        Kind::Bool if !value.is_boolean() => wrong("a boolean"),
        Kind::Int if !(value.is_i64() || value.is_u64()) => wrong("an integer"),
        Kind::Double if !value.is_number() => wrong("a number"),
        Kind::String if !value.is_string() => wrong("a string"),
        Kind::Object if !value.is_object() => wrong("an object"),
        Kind::Enum => {
            let enumeration = expected.enumeration.as_deref().unwrap_or_default();
            let Some(name) = value.as_str() else {
                return wrong("an enumeration member name");
            };
            if schema.enum_has(enumeration, name) {
                return Ok(());
            }
            Err(unknown_member(expected, schema))
        }
        Kind::Bool | Kind::Int | Kind::Double | Kind::String | Kind::Object | Kind::Opaque => {
            Ok(())
        }
    }
}

/// What a value outside an enumeration is reported as and read as: the
/// enumeration's zero member, as upstream's converter does.
fn unknown_member(expected: &ValueType, schema: &Schema) -> (Why, Option<Value>) {
    let enumeration = expected.enumeration.as_deref().unwrap_or_default();
    let fallback = schema.enum_zero(enumeration).unwrap_or_default().to_owned();
    (
        Why::UnknownEnumValue {
            fallback: fallback.clone(),
        },
        Some(Value::from(fallback)),
    )
}

/// Reads the `Config` object. Retired properties that forward to a successor
/// have already been folded into it by the version steps.
pub(crate) fn read_config(
    config: &Map<String, Value>,
    schema: &Schema,
    report: &mut Report,
) -> StagedSettings {
    let mut staged = StagedSettings::default();
    walk(config, "", schema, report, &mut staged);
    report.count("settings changed from default", staged.values.len());
    staged
}

/// Recognized NeeView config keys that are intentionally declined rather than
/// staged: Windows-only integrations, Susie plugins, WIC metadata, and
/// disposable thumbnail cache paths.
fn explicit_decline(path: &str) -> Option<(DeclineCategory, &'static str)> {
    if path == "Susie" || path.starts_with("Susie.") {
        return Some((
            DeclineCategory::Susie,
            "Susie plugin settings are Windows-only and not imported",
        ));
    }
    match path {
        "Image.Standard.UseWicInformation" => Some((
            DeclineCategory::Wic,
            "Windows Imaging Component (WIC) metadata is Windows-only and not imported",
        )),
        "Thumbnail.ThumbnailCacheFilePath" => Some((
            DeclineCategory::CacheOrBinary,
            "thumbnail cache paths are disposable and never imported",
        )),
        "Archive.SevenZip.X86DllPath" | "Archive.SevenZip.X64DllPath" => Some((
            DeclineCategory::WindowsOnly,
            "Windows 7-Zip DLL paths are not imported; Leafturn uses its built-in archive providers",
        )),
        "System.IsTaskTrayEnabled" => Some((
            DeclineCategory::WindowsOnly,
            "Windows system tray integration is not imported",
        )),
        "Fonts.IsClearTypeEnabled" => Some((
            DeclineCategory::WindowsOnly,
            "Windows ClearType rendering setting is not imported",
        )),
        "Window.IsRestoreAeroSnapPlacement"
        | "Window.IsCaptionEmulateInFullScreen"
        | "Window.MouseActivateAndEat"
        | "Window.WindowPlacement" => Some((
            DeclineCategory::WindowsOnly,
            "Windows-specific window manager setting is not imported",
        )),
        _ => None,
    }
}

fn walk(
    object: &Map<String, Value>,
    prefix: &str,
    schema: &Schema,
    report: &mut Report,
    staged: &mut StagedSettings,
) {
    for (name, value) in object {
        let path = format!("{prefix}{name}");
        let at = format!("Config.{path}");
        let Some(property) = schema.config.get(&path) else {
            report.unmapped(USER_SETTING, at, value, Why::UnknownKey);
            continue;
        };
        if property.json == JsonAccess::None {
            report.unmapped(USER_SETTING, at, value, Why::IgnoredByUpstream);
            continue;
        }
        if property.obsolete.is_some() {
            report.unmapped(USER_SETTING, at, value, Why::LegacyNotMigrated);
            continue;
        }
        if let Err((why, fallback)) = check(value, &property.value, schema) {
            report.unmapped(USER_SETTING, at, value, why);
            if let Some(fallback) = fallback {
                staged.values.insert(path, fallback);
            }
            continue;
        }
        match value
            .as_object()
            .filter(|_| property.value.kind == Kind::Object)
        {
            Some(children) => walk(children, &format!("{path}."), schema, report, staged),
            None => {
                if let Some((category, reason)) = explicit_decline(&path) {
                    report.decline(USER_SETTING, at, category, reason);
                } else {
                    staged.values.insert(path, value.clone());
                }
            }
        }
    }
}

impl StagedSettings {
    fn name(&self, path: &str) -> Option<&str> {
        self.values.get(path).and_then(Value::as_str)
    }

    fn flag(&self, path: &str, default: bool) -> bool {
        self.values
            .get(path)
            .and_then(Value::as_bool)
            .unwrap_or(default)
    }

    /// The page slider's `Slider` section as native settings.
    ///
    /// A missing key holds NeeView's default. `Thickness` is taken as
    /// NeeView's setter takes it, clamped to 15 to 50 and rounded to five
    /// places. The enumerations arrive already read as upstream's fuzzy
    /// converter reads them, an unknown member as its zero member.
    /// `IsHidePageSlider`, `IsHidePageSliderInAutoHideMode`, `Opacity` and
    /// `IsVisiblePlaylistMark` have no native setting and stay staged under
    /// their NeeView paths.
    #[must_use]
    pub fn slider(&self) -> SliderSettings {
        let default = SliderSettings::default();
        let at = |name: &str| format!("Slider.{name}");
        let name = |key: &str| self.name(&at(key));
        let thickness = self
            .values
            .get(&at("Thickness"))
            .and_then(Value::as_f64)
            .map_or(default.thickness, |thickness| {
                (thickness.clamp(15.0, 50.0) * 1e5).round_ties_even() / 1e5
            });
        SliderSettings {
            is_enabled: self.flag(&at("IsEnabled"), default.is_enabled),
            thickness,
            index_layout: match name("SliderIndexLayout") {
                Some("None") => SliderIndexLayout::None,
                Some("Left") => SliderIndexLayout::Left,
                Some("Right") => SliderIndexLayout::Right,
                _ => default.index_layout,
            },
            direction: match name("SliderDirection") {
                Some("LeftToRight") => SliderDirection::LeftToRight,
                Some("RightToLeft") => SliderDirection::RightToLeft,
                Some("SyncBookReadDirection") => SliderDirection::SyncBookReadDirection,
                _ => default.direction,
            },
            is_sync_page_mode: self.flag(&at("IsSyncPageMode"), default.is_sync_page_mode),
            mouse_wheel_action: match name("MouseWheelAction") {
                Some("MovePage") => SliderMouseWheelAction::MovePage,
                Some("CommandDependent") => SliderMouseWheelAction::CommandDependent,
                _ => default.mouse_wheel_action,
            },
            is_linked_film_strip: self
                .flag(&at("IsSliderLinkedFilmStrip"), default.is_linked_film_strip),
        }
    }

    /// `BookSetting` or `BookSettingDefault` as a typed setting.
    #[must_use]
    pub fn book_setting(&self, section: &str) -> BookSetting {
        let default = BookSetting::default();
        let at = |name: &str| format!("{section}.{name}");
        BookSetting {
            page: String::new(),
            page_mode: self
                .name(&at("PageMode"))
                .and_then(props::page_mode)
                .unwrap_or(default.page_mode),
            read_order: self
                .name(&at("BookReadOrder"))
                .and_then(props::read_order)
                .unwrap_or(default.read_order),
            divide_page: self.flag(&at("IsSupportedDividePage"), default.divide_page),
            single_first_page: self
                .flag(&at("IsSupportedSingleFirstPage"), default.single_first_page),
            single_last_page: self.flag(&at("IsSupportedSingleLastPage"), default.single_last_page),
            wide_page: self.flag(&at("IsSupportedWidePage"), default.wide_page),
            recursive_folder: self.flag(&at("IsRecursiveFolder"), default.recursive_folder),
            sort_mode: self
                .name(&at("SortMode"))
                .and_then(props::sort_mode)
                .unwrap_or(default.sort_mode),
            auto_rotate: self
                .name(&at("AutoRotate"))
                .and_then(props::auto_rotate)
                .unwrap_or(default.auto_rotate),
            base_scale: self
                .values
                .get(&at("BaseScale"))
                .and_then(Value::as_f64)
                .unwrap_or(default.base_scale),
            effect_profile_id: self
                .values
                .get(&at("EffectProfileId"))
                .and_then(Value::as_i64)
                .and_then(|id| i32::try_from(id).ok())
                .unwrap_or(default.effect_profile_id),
        }
    }

    /// `BookSettingPolicy` as a typed per-field policy.
    #[must_use]
    pub fn book_setting_policy(&self) -> BookSettingPolicy {
        let default = BookSettingPolicy::default();
        let mode = |name: &str, default: SelectMode| match self
            .name(&format!("BookSettingPolicy.{name}"))
        {
            Some("Default") => SelectMode::Default,
            Some("Continue") => SelectMode::Continue,
            Some("RestoreOrDefault") => SelectMode::RestoreOrDefault,
            Some("RestoreOrContinue") => SelectMode::RestoreOrContinue,
            Some("RestoreOrDefaultReset") => SelectMode::RestoreOrDefaultReset,
            _ => default,
        };
        BookSettingPolicy {
            page: match self.name("BookSettingPolicy.Page") {
                Some("Default") => PageSelectMode::Default,
                Some("RestoreOrDefault") => PageSelectMode::RestoreOrDefault,
                Some("RestoreOrDefaultReset") => PageSelectMode::RestoreOrDefaultReset,
                _ => default.page,
            },
            page_mode: mode("PageMode", default.page_mode),
            read_order: mode("BookReadOrder", default.read_order),
            divide_page: mode("IsSupportedDividePage", default.divide_page),
            single_first_page: mode("IsSupportedSingleFirstPage", default.single_first_page),
            single_last_page: mode("IsSupportedSingleLastPage", default.single_last_page),
            wide_page: mode("IsSupportedWidePage", default.wide_page),
            recursive_folder: mode("IsRecursiveFolder", default.recursive_folder),
            sort_mode: mode("SortMode", default.sort_mode),
            auto_rotate: mode("AutoRotate", default.auto_rotate),
            base_scale: mode("BaseScale", default.base_scale),
            effect_profile_id: mode("EffectProfileId", default.effect_profile_id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::neeview::schema::testing::mini;
    use lt_core::book_setting::{AutoRotate, PageMode, PageSortMode, ReadOrder};
    use serde_json::json;

    fn read(config: Value) -> (StagedSettings, Report) {
        let mut report = Report::default();
        let staged = read_config(config.as_object().unwrap(), &mini(), &mut report);
        (staged, report)
    }

    #[test]
    fn valid_values_are_staged_by_path_and_null_only_where_nullable() {
        let (staged, report) = read(json!({
            "Book": { "WideRatio": 1.5, "ExcludeRegexes": "^x$", "TerminalSound": null },
            "Performance": { "CacheMemorySize": 400 },
            "BookSetting": { "SortMode": "Random" }
        }));
        assert!(report.unmapped.is_empty());
        assert_eq!(staged.values["Book.WideRatio"], json!(1.5));
        assert_eq!(staged.values["Book.ExcludeRegexes"], json!("^x$"));
        assert_eq!(staged.values["Book.TerminalSound"], Value::Null);
        assert_eq!(staged.values["BookSetting.SortMode"], json!("Random"));
        assert_eq!(report.counts["settings changed from default"], 5);
    }

    #[test]
    fn each_kind_of_bad_value_is_reported_with_its_reason() {
        let (staged, report) = read(json!({
            "Book": { "WideRatio": "wide", "IsInsertDummyPage": 1, "TerminalSound": 3, "Mystery": true },
            "Performance": { "CacheMemorySize": 1.5 },
            "System": 4,
            "History": { "LimitSize": null },
            "BookSetting": { "PageMode": 2, "SortMode": "Sideways" },
            "Pagemark": "old",
            "Control": { "IsSelected": true },
            "Nowhere": {}
        }));
        let found: Vec<_> = report
            .unmapped
            .iter()
            .map(|unmapped| (unmapped.at.as_str(), unmapped.why.clone()))
            .collect();
        assert_eq!(
            found,
            [
                (
                    "Config.Book.WideRatio",
                    Why::WrongType {
                        expected: "a number"
                    }
                ),
                (
                    "Config.Book.IsInsertDummyPage",
                    Why::WrongType {
                        expected: "a boolean"
                    }
                ),
                (
                    "Config.Book.TerminalSound",
                    Why::WrongType {
                        expected: "a string"
                    }
                ),
                ("Config.Book.Mystery", Why::UnknownKey),
                (
                    "Config.Performance.CacheMemorySize",
                    Why::WrongType {
                        expected: "an integer"
                    }
                ),
                (
                    "Config.System",
                    Why::WrongType {
                        expected: "an object"
                    }
                ),
                (
                    "Config.History.LimitSize",
                    Why::WrongType {
                        expected: "a value, not null"
                    }
                ),
                (
                    "Config.BookSetting.PageMode",
                    Why::WrongType {
                        expected: "an enumeration member name"
                    }
                ),
                (
                    "Config.BookSetting.SortMode",
                    Why::UnknownEnumValue {
                        fallback: "FileName".into()
                    }
                ),
                ("Config.Pagemark", Why::IgnoredByUpstream),
                ("Config.Control", Why::IgnoredByUpstream),
                ("Config.Nowhere", Why::UnknownKey),
            ]
        );
        assert_eq!(staged.values.len(), 1);
        assert_eq!(staged.values["BookSetting.SortMode"], json!("FileName"));
    }

    #[test]
    fn retired_properties_that_reach_the_reader_are_reported_as_legacy() {
        let (staged, report) = read(json!({
            "Panels": { "IsVisibleItemsCount": true },
            "View": { "IsLimitMove": false },
            "WindowTittle": { "WindowTitleFormat1": "x" }
        }));
        assert!(staged.values.is_empty());
        let found: Vec<_> = report
            .unmapped
            .iter()
            .map(|unmapped| (unmapped.at.as_str(), unmapped.why.clone()))
            .collect();
        assert_eq!(
            found,
            [
                ("Config.Panels.IsVisibleItemsCount", Why::LegacyNotMigrated),
                ("Config.View.IsLimitMove", Why::LegacyNotMigrated),
                ("Config.WindowTittle", Why::LegacyNotMigrated),
            ]
        );
    }

    #[test]
    fn typed_book_settings_and_policy_come_from_staged_names() {
        let (staged, _) = read(json!({
            "BookSettingDefault": {
                "PageMode": "WidePage", "BookReadOrder": "LeftToRight", "IsSupportedDividePage": true,
                "IsSupportedSingleFirstPage": true, "IsSupportedSingleLastPage": true, "IsSupportedWidePage": false,
                "IsRecursiveFolder": true, "SortMode": "SizeDescending", "AutoRotate": "ForcedRight",
                "BaseScale": 0.75, "EffectProfileId": 4
            },
            "BookSettingPolicy": {
                "Page": "RestoreOrDefaultReset", "PageMode": "Default", "BookReadOrder": "Continue",
                "IsSupportedDividePage": "RestoreOrContinue", "IsSupportedSingleFirstPage": "RestoreOrDefaultReset",
                "EffectProfileId": "RestoreOrDefault"
            }
        }));
        assert_eq!(
            staged.book_setting("BookSettingDefault"),
            BookSetting {
                page: String::new(),
                page_mode: PageMode::WidePage,
                read_order: ReadOrder::LeftToRight,
                divide_page: true,
                single_first_page: true,
                single_last_page: true,
                wide_page: false,
                recursive_folder: true,
                sort_mode: PageSortMode::SizeDescending,
                auto_rotate: AutoRotate::ForcedRight,
                base_scale: 0.75,
                effect_profile_id: 4,
            }
        );
        assert_eq!(staged.book_setting("BookSetting"), BookSetting::default());
        assert_eq!(
            staged.book_setting_policy(),
            BookSettingPolicy {
                page: PageSelectMode::RestoreOrDefaultReset,
                page_mode: SelectMode::Default,
                read_order: SelectMode::Continue,
                divide_page: SelectMode::RestoreOrContinue,
                single_first_page: SelectMode::RestoreOrDefaultReset,
                effect_profile_id: SelectMode::RestoreOrDefault,
                ..BookSettingPolicy::default()
            }
        );
        assert_eq!(
            StagedSettings::default().book_setting_policy(),
            BookSettingPolicy::default()
        );
    }

    #[test]
    fn page_policy_names_map_to_their_modes() {
        for (name, expected) in [
            ("Default", PageSelectMode::Default),
            ("RestoreOrDefault", PageSelectMode::RestoreOrDefault),
        ] {
            let (staged, _) = read(
                json!({ "BookSettingPolicy": { "Page": name, "PageMode": "RestoreOrDefault" } }),
            );
            assert_eq!(staged.book_setting_policy().page, expected);
        }
    }

    #[test]
    fn windows_only_susie_wic_and_cache_settings_are_explicitly_declined() {
        let mut report = Report::default();
        let full = crate::neeview::schema::Schema::neeview_46_3();
        let config = json!({
            "Susie": { "IsEnabled": true, "SusiePluginPath": "C:\\Susie" },
            "Image": { "Standard": { "UseWicInformation": true } },
            "Archive": { "SevenZip": { "X64DllPath": "C:\\7z.dll" } },
            "System": { "IsTaskTrayEnabled": true, "Language": "ja" },
            "Fonts": { "IsClearTypeEnabled": false },
            "Window": { "IsRestoreAeroSnapPlacement": false },
            "Thumbnail": { "ThumbnailCacheFilePath": "C:\\Cache.db" }
        });
        let staged = read_config(config.as_object().unwrap(), full, &mut report);
        assert_eq!(staged.values.len(), 1);
        assert_eq!(staged.values["System.Language"], json!("ja"));
        assert!(report.unmapped.is_empty());
        let declined: Vec<_> = report
            .declined
            .iter()
            .map(|item| (item.at.as_str(), item.category))
            .collect();
        assert_eq!(
            declined,
            [
                ("Config.Susie.IsEnabled", DeclineCategory::Susie),
                ("Config.Susie.SusiePluginPath", DeclineCategory::Susie),
                (
                    "Config.Image.Standard.UseWicInformation",
                    DeclineCategory::Wic
                ),
                (
                    "Config.Archive.SevenZip.X64DllPath",
                    DeclineCategory::WindowsOnly
                ),
                (
                    "Config.System.IsTaskTrayEnabled",
                    DeclineCategory::WindowsOnly
                ),
                (
                    "Config.Fonts.IsClearTypeEnabled",
                    DeclineCategory::WindowsOnly
                ),
                (
                    "Config.Window.IsRestoreAeroSnapPlacement",
                    DeclineCategory::WindowsOnly
                ),
                (
                    "Config.Thumbnail.ThumbnailCacheFilePath",
                    DeclineCategory::CacheOrBinary
                ),
            ]
        );
    }
}
