//! The `Config` object of `UserSetting.json`, checked against the schema.
//!
//! NeeView writes only values that differ from its defaults
//! (`DiffJsonConverter` in `NeeView/Config/DiffJsonConverter.cs`), so an
//! absent property means "default". The reader drops properties it does not
//! know (`reader.Skip()`), which is where the unmapped report comes from.

use std::collections::BTreeMap;

use lt_core::book_setting::{BookSetting, BookSettingKey, BookSettingPolicy, SelectMode};
use lt_core::loupe::LongButtonDownMode;
use lt_core::reading::PageEndAction;
use lt_core::slider::{SliderDirection, SliderIndexLayout, SliderMouseWheelAction};
use lt_core::slideshow::{MAX_INTERVAL_SECS, MIN_INTERVAL_SECS};
use lt_core::strip::StripOrientation;
use serde_json::{Map, Value};

use crate::native::{
    ImageStandardSettings, ImageSvgSettings, LoupeSettings, MouseSettings, SlideShowSettings,
    SliderSettings, StripSettings,
};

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

fn invalid_native_number(path: &str, value: &Value) -> Option<Why> {
    let (valid, expected) = match path {
        "BookSetting.BaseScale"
        | "BookSettingDefault.BaseScale"
        | "View.ViewOriginCenterRatio"
        | "Loupe.MinimumScale"
        | "Loupe.MaximumScale"
        | "Loupe.DefaultScale"
        | "Loupe.ScaleStep"
        | "Mouse.LongButtonDownTime" => (
            value.as_f64().is_some_and(props::positive_number),
            "a finite positive number",
        ),
        "View.AngleFrequency" | "View.ScrollDuration" | "View.PageMoveDuration" | "Loupe.Speed" => {
            (
                value.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0),
                "a finite nonnegative number",
            )
        }
        "BookSetting.EffectProfileId" | "BookSettingDefault.EffectProfileId" => (
            value.as_i64().is_some_and(|n| i32::try_from(n).is_ok()),
            "a 32-bit signed integer",
        ),
        _ => return None,
    };
    (!valid).then_some(Why::InvalidValue { expected })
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
        if let Some(why) = invalid_native_number(&path, value) {
            report.unmapped(USER_SETTING, at, value, why);
            continue;
        }
        if path == "EffectProfiles" {
            staged.values.insert(path, value.clone());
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
    /// `Opacity` is rounded as NeeView's setter rounds it and clamped to 0 to
    /// 1, the range its settings page offers and the native file accepts.
    /// `IsVisiblePlaylistMark` has no native setting and stays staged under
    /// its NeeView path.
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
            is_hide_page_slider: self.flag(&at("IsHidePageSlider"), default.is_hide_page_slider),
            is_hide_page_slider_in_auto_hide_mode: self.flag(
                &at("IsHidePageSliderInAutoHideMode"),
                default.is_hide_page_slider_in_auto_hide_mode,
            ),
            opacity: self
                .values
                .get(&at("Opacity"))
                .and_then(Value::as_f64)
                .map_or(default.opacity, |opacity| {
                    (opacity.clamp(0.0, 1.0) * 1e5).round_ties_even() / 1e5
                }),
        }
    }

    /// The `Loupe` section as native settings.
    ///
    /// Missing keys take NeeView 46.3's defaults. Numeric values are rounded to
    /// five places as upstream's setters round them and clamped into the native
    /// schema bounds (`MinimumScale <= DefaultScale <= MaximumScale`), with
    /// non-finite or non-positive values falling back to their defaults.
    #[must_use]
    pub fn loupe(&self) -> LoupeSettings {
        use lt_core::loupe::{
            MAX_SCALE, MAX_SCALE_STEP, MAX_SPEED, MIN_SCALE, MIN_SCALE_STEP, MIN_SPEED,
        };

        let default = LoupeSettings::default();
        let at = |name: &str| format!("Loupe.{name}");
        let round = |v: f64| (v * 1e5).round_ties_even() / 1e5;
        let positive = |key: &str, min: f64, max: f64, fallback: f64| {
            self.values
                .get(&at(key))
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v > 0.0)
                .map_or(fallback, |v| round(v.clamp(min, max)))
        };
        let minimum_scale = positive("MinimumScale", MIN_SCALE, MAX_SCALE, default.minimum_scale);
        let maximum_scale = positive("MaximumScale", MIN_SCALE, MAX_SCALE, default.maximum_scale)
            .max(minimum_scale);
        let default_scale = positive("DefaultScale", MIN_SCALE, MAX_SCALE, default.default_scale)
            .clamp(minimum_scale, maximum_scale);
        let scale_step = positive(
            "ScaleStep",
            MIN_SCALE_STEP,
            MAX_SCALE_STEP,
            default.scale_step,
        );
        let speed = self
            .values
            .get(&at("Speed"))
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map_or(default.speed, |v| round(v.clamp(MIN_SPEED, MAX_SPEED)));
        LoupeSettings {
            is_loupe_center: self.flag(&at("IsLoupeCenter"), default.is_loupe_center),
            minimum_scale,
            maximum_scale,
            default_scale,
            scale_step,
            is_reset_by_restart: self.flag(&at("IsResetByRestart"), default.is_reset_by_restart),
            is_reset_by_page_changed: self.flag(
                &at("IsResetByPageChanged"),
                default.is_reset_by_page_changed,
            ),
            is_wheel_scaling_enabled: self.flag(
                &at("IsWheelScalingEnabled"),
                default.is_wheel_scaling_enabled,
            ),
            speed,
            is_escape_key_enabled: self
                .flag(&at("IsEscapeKeyEnabled"), default.is_escape_key_enabled),
            is_visible_loupe_info: self
                .flag(&at("IsVisibleLoupeInfo"), default.is_visible_loupe_info),
            is_base_on_original: self.flag(&at("IsBaseOnOriginal"), default.is_base_on_original),
        }
    }

    /// The long-press fields of the `Mouse` section as native settings.
    ///
    /// Upstream `LongButtonDownMode` variants not yet implemented (`AutoScroll`,
    /// `Repeat`) map to `None` so an unimplemented mode never activates loupe
    /// unexpectedly.
    #[must_use]
    pub fn mouse(&self) -> MouseSettings {
        use lt_core::loupe::{MAX_LONG_BUTTON_DOWN_TIME_SECS, MIN_LONG_BUTTON_DOWN_TIME_SECS};

        let default = MouseSettings::default();
        let long_button_down_mode = match self.name("Mouse.LongButtonDownMode") {
            Some("Loupe") => LongButtonDownMode::Loupe,
            Some(_) => LongButtonDownMode::None,
            None => default.long_button_down_mode,
        };
        let long_button_down_time = self
            .values
            .get("Mouse.LongButtonDownTime")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or(default.long_button_down_time, |v| {
                let clamped = v.clamp(
                    MIN_LONG_BUTTON_DOWN_TIME_SECS,
                    MAX_LONG_BUTTON_DOWN_TIME_SECS,
                );
                (clamped * 1e5).round_ties_even() / 1e5
            });
        MouseSettings {
            long_button_down_mode,
            long_button_down_time,
        }
    }

    /// Continuous strip / panorama settings mapped from NeeView's `Book` section.
    ///
    /// Maps `Book.IsPanorama`, `Book.Orientation`, and non-negative `Book.FrameSpace`
    /// (clamped to `0..=256` px; negative sentinel values map to `0.0`).
    #[must_use]
    pub fn strip(&self) -> StripSettings {
        let default = StripSettings::default();
        let gap = self
            .values
            .get("Book.FrameSpace")
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite() && *value >= 0.0)
            .map_or(default.gap, |value| value.clamp(0.0, 256.0));
        StripSettings {
            is_panorama: self.flag("Book.IsPanorama", default.is_panorama),
            orientation: match self.name("Book.Orientation") {
                Some("Horizontal") => StripOrientation::Horizontal,
                Some("Vertical") => StripOrientation::Vertical,
                _ => default.orientation,
            },
            gap,
        }
    }

    /// Slideshow settings mapped from NeeView's `SlideShow` section.
    ///
    /// `SlideShowInterval` is clamped to `[MIN_INTERVAL_SECS, MAX_INTERVAL_SECS]`
    /// when finite; `PageEndAction` follows NeeView's spelling; `TimerResetGesture`
    /// maps `None` to `pause_on_interaction = false` and `InputAction`/`MouseMove`
    /// to `true`.
    #[must_use]
    pub fn slide_show(&self) -> SlideShowSettings {
        let default = SlideShowSettings::default();
        let interval_secs = self
            .values
            .get("SlideShow.SlideShowInterval")
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite() && *value > 0.0)
            .map_or(default.interval_secs, |value| {
                value.clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS)
            });
        let page_end_action = match self.name("SlideShow.PageEndAction") {
            Some("None") => PageEndAction::None,
            Some("NextBook") => PageEndAction::NextBook,
            Some("Loop") => PageEndAction::Loop,
            Some("SeamlessLoop") => PageEndAction::SeamlessLoop,
            Some("Dialog") => PageEndAction::Dialog,
            _ => default.page_end_action,
        };
        let pause_on_interaction = match self.name("SlideShow.TimerResetGesture") {
            Some("None") => false,
            Some("InputAction" | "MouseMove") => true,
            _ => default.pause_on_interaction,
        };
        SlideShowSettings {
            interval_secs,
            page_end_action,
            direction: default.direction,
            pause_on_interaction,
        }
    }

    /// The `Image.Standard` animation switches as native settings. A missing
    /// key holds NeeView's default, on. The section's other keys have no
    /// native setting and stay staged under their NeeView paths.
    #[must_use]
    pub fn image_standard(&self) -> ImageStandardSettings {
        let default = ImageStandardSettings::default();
        let flag = |name: &str, default| self.flag(&format!("Image.Standard.{name}"), default);
        ImageStandardSettings {
            is_animated_gif_enabled: flag("IsAnimatedGifEnabled", default.is_animated_gif_enabled),
            is_animated_png_enabled: flag("IsAnimatedPngEnabled", default.is_animated_png_enabled),
            is_animated_webp_enabled: flag(
                "IsAnimatedWebpEnabled",
                default.is_animated_webp_enabled,
            ),
        }
    }

    /// The `Image.Svg` settings as native settings. A missing key holds
    /// NeeView's default, on.
    #[must_use]
    pub fn image_svg(&self) -> ImageSvgSettings {
        let default = ImageSvgSettings::default();
        ImageSvgSettings {
            is_enabled: self.flag("Image.Svg.IsEnabled", default.is_enabled),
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
                .filter(|&n| props::positive_number(n))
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
        let mut policy = BookSettingPolicy::default();
        for (key, name) in [
            (BookSettingKey::Page, "Page"),
            (BookSettingKey::PageMode, "PageMode"),
            (BookSettingKey::ReadOrder, "BookReadOrder"),
            (BookSettingKey::DividePage, "IsSupportedDividePage"),
            (
                BookSettingKey::SingleFirstPage,
                "IsSupportedSingleFirstPage",
            ),
            (BookSettingKey::SingleLastPage, "IsSupportedSingleLastPage"),
            (BookSettingKey::WidePage, "IsSupportedWidePage"),
            (BookSettingKey::RecursiveFolder, "IsRecursiveFolder"),
            (BookSettingKey::SortMode, "SortMode"),
            (BookSettingKey::AutoRotate, "AutoRotate"),
            (BookSettingKey::BaseScale, "BaseScale"),
            (BookSettingKey::EffectProfileId, "EffectProfileId"),
        ] {
            let mode = match self.name(&format!("BookSettingPolicy.{name}")) {
                Some("Default") => SelectMode::Default,
                Some("Continue") => SelectMode::Continue,
                Some("RestoreOrDefault") => SelectMode::RestoreOrDefault,
                Some("RestoreOrContinue") => SelectMode::RestoreOrContinue,
                Some("RestoreOrDefaultReset") => SelectMode::RestoreOrDefaultReset,
                _ => policy.mode_for(key),
            };
            policy.set_mode(key, mode);
        }
        policy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::neeview::schema::testing::mini;
    use lt_core::book_setting::{AutoRotate, PageMode, PageSelectMode, PageSortMode, ReadOrder};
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

    #[test]
    fn loupe_and_mouse_long_press_settings_map_from_staged_neeview_config() {
        let mut staged = StagedSettings::default();
        assert_eq!(staged.loupe(), LoupeSettings::default());
        assert_eq!(staged.mouse(), MouseSettings::default());

        staged
            .values
            .insert("Loupe.DefaultScale".into(), json!(3.5));
        staged
            .values
            .insert("Loupe.MinimumScale".into(), json!(1.5));
        staged
            .values
            .insert("Loupe.MaximumScale".into(), json!(15.0));
        staged.values.insert("Loupe.ScaleStep".into(), json!(0.25));
        staged.values.insert("Loupe.Speed".into(), json!(0.0));
        staged
            .values
            .insert("Loupe.IsLoupeCenter".into(), json!(true));
        staged
            .values
            .insert("Loupe.IsBaseOnOriginal".into(), json!(true));
        staged
            .values
            .insert("Loupe.IsVisibleLoupeInfo".into(), json!(false));
        staged
            .values
            .insert("Mouse.LongButtonDownMode".into(), json!("AutoScroll"));
        staged
            .values
            .insert("Mouse.LongButtonDownTime".into(), json!(0.6));

        let loupe = staged.loupe();
        assert_eq!(loupe.default_scale, 3.5);
        assert_eq!(loupe.minimum_scale, 1.5);
        assert_eq!(loupe.maximum_scale, 15.0);
        assert_eq!(loupe.scale_step, 0.25);
        assert_eq!(loupe.speed, 0.0);
        assert!(loupe.is_loupe_center);
        assert!(loupe.is_base_on_original);
        assert!(!loupe.is_visible_loupe_info);

        let mouse = staged.mouse();
        assert_eq!(mouse.long_button_down_mode, LongButtonDownMode::None);
        assert_eq!(mouse.long_button_down_time, 0.6);

        // Invalid non-positive values fall back to upstream defaults.
        staged
            .values
            .insert("Loupe.DefaultScale".into(), json!(0.0));
        staged
            .values
            .insert("Mouse.LongButtonDownMode".into(), json!("Loupe"));
        staged
            .values
            .insert("Mouse.LongButtonDownTime".into(), json!(-1.0));
        assert_eq!(
            staged.loupe().default_scale,
            LoupeSettings::default().default_scale
        );
        assert_eq!(
            staged.mouse().long_button_down_mode,
            LongButtonDownMode::Loupe
        );
        // Out-of-range or inverted upstream values clamp cleanly into valid native bounds.
        staged
            .values
            .insert("Loupe.MinimumScale".into(), json!(8.0));
        staged
            .values
            .insert("Loupe.MaximumScale".into(), json!(2.0));
        staged
            .values
            .insert("Loupe.DefaultScale".into(), json!(1e200));
        staged
            .values
            .insert("Mouse.LongButtonDownTime".into(), json!(5.0));
        let clamped_loupe = staged.loupe();
        assert_eq!(clamped_loupe.minimum_scale, 8.0);
        assert_eq!(clamped_loupe.maximum_scale, 8.0);
        assert_eq!(clamped_loupe.default_scale, 8.0);
        assert_eq!(staged.mouse().long_button_down_time, 2.0);
    }
}
