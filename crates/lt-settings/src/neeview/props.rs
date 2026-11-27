//! Per-book memory as NeeView stores it.
//!
//! 46.x writes a compact `Props` string beside `Page`
//! (`BookMemento.ToPropertiesString` / `ParseWithProperties` in
//! `NeeView/Book/BookMemento.cs`); earlier versions wrote a `Books` array of
//! whole `BookMemento` objects.

use lt_core::book_setting::{AutoRotate, BookSetting, PageMode, PageSortMode, ReadOrder};
use serde_json::{Map, Value};

use super::report::{Report, Why};

pub(super) fn positive_number(number: f64) -> bool {
    number.is_finite() && number > 0.0
}

const INVALID_SCALE: Why = Why::InvalidValue {
    expected: "a finite positive scale",
};

/// A book's remembered settings and random-order seed.
#[derive(Clone, Debug, PartialEq)]
pub struct Memory {
    /// Settings, including the page to resume on.
    pub setting: BookSetting,
    /// Seed of the random page order.
    pub sort_seed: i32,
}

/// What `new BookMemento()` holds upstream: enumeration zero values, wide
/// pages supported, scale 1. This is not the configured default setting.
fn blank(page: &str) -> Memory {
    Memory {
        setting: BookSetting {
            page: page.to_owned(),
            page_mode: PageMode::SinglePage,
            read_order: ReadOrder::RightToLeft,
            divide_page: false,
            single_first_page: false,
            single_last_page: false,
            wide_page: true,
            recursive_folder: false,
            sort_mode: PageSortMode::FileName,
            auto_rotate: AutoRotate::None,
            base_scale: 1.0,
            effect_profile_id: 0,
        },
        sort_seed: 0,
    }
}

pub(crate) fn page_mode(name: &str) -> Option<PageMode> {
    Some(match name {
        "SinglePage" => PageMode::SinglePage,
        "WidePage" => PageMode::WidePage,
        _ => return None,
    })
}

pub(crate) fn read_order(name: &str) -> Option<ReadOrder> {
    Some(match name {
        "RightToLeft" => ReadOrder::RightToLeft,
        "LeftToRight" => ReadOrder::LeftToRight,
        _ => return None,
    })
}

pub(crate) fn sort_mode(name: &str) -> Option<PageSortMode> {
    Some(match name {
        "FileName" => PageSortMode::FileName,
        "FileNameDescending" => PageSortMode::FileNameDescending,
        "FileType" => PageSortMode::FileType,
        "FileTypeDescending" => PageSortMode::FileTypeDescending,
        "TimeStamp" => PageSortMode::TimeStamp,
        "TimeStampDescending" => PageSortMode::TimeStampDescending,
        "Size" => PageSortMode::Size,
        "SizeDescending" => PageSortMode::SizeDescending,
        "Entry" => PageSortMode::Entry,
        "EntryDescending" => PageSortMode::EntryDescending,
        "Random" => PageSortMode::Random,
        _ => return None,
    })
}

pub(crate) fn auto_rotate(name: &str) -> Option<AutoRotate> {
    Some(match name {
        "None" => AutoRotate::None,
        "Left" => AutoRotate::Left,
        "Right" => AutoRotate::Right,
        "ForcedLeft" => AutoRotate::ForcedLeft,
        "ForcedRight" => AutoRotate::ForcedRight,
        _ => return None,
    })
}

/// Reads a 46.x `Page` + `Props` pair.
///
/// A flag absent from `Props` leaves the blank value. Since the blank memory
/// supports wide pages and the only token is `IsWide`, a book saved with wide
/// pages off reads back with them on; that is what 46.3 does.
pub fn from_props(
    page: &str,
    props: Option<&str>,
    file: &str,
    at: &str,
    report: &mut Report,
) -> Memory {
    let mut memory = blank(page);
    let setting = &mut memory.setting;
    for token in props
        .unwrap_or_default()
        .split([' ', ','])
        .filter(|token| !token.is_empty())
    {
        let (key, value) = match token.split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (token, None),
        };
        let mut reject =
            |why| report.unmapped(file, format!("{at} Props"), &Value::from(token), why);
        match (key, value) {
            ("IsDivide", None) => setting.divide_page = true,
            ("IsSingleFirst", None) => setting.single_first_page = true,
            ("IsSingleLast", None) => setting.single_last_page = true,
            ("IsWide", None) => setting.wide_page = true,
            ("IsRecursive", None) => setting.recursive_folder = true,
            ("Sort", Some(name)) => match sort_mode(name) {
                Some(mode) => setting.sort_mode = mode,
                None => reject(Why::UnknownEnumValue {
                    fallback: "FileName".into(),
                }),
            },
            ("Rot", Some(name)) => match auto_rotate(name) {
                Some(rotate) => setting.auto_rotate = rotate,
                None => reject(Why::UnknownEnumValue {
                    fallback: "None".into(),
                }),
            },
            ("Base", Some(number)) => match number.parse() {
                Ok(scale) if positive_number(scale) => setting.base_scale = scale,
                Ok(_) => reject(INVALID_SCALE),
                Err(_) => reject(Why::WrongType {
                    expected: "a number",
                }),
            },
            ("Seed", Some(number)) => match number.parse() {
                Ok(seed) => memory.sort_seed = seed,
                Err(_) => reject(Why::WrongType {
                    expected: "an integer",
                }),
            },
            ("Fx", Some(number)) => match number.parse() {
                Ok(profile) => setting.effect_profile_id = profile,
                Err(_) => reject(Why::WrongType {
                    expected: "an integer",
                }),
            },
            (name, None) => match (page_mode(name), read_order(name)) {
                (Some(mode), _) => setting.page_mode = mode,
                (None, Some(order)) => setting.read_order = order,
                (None, None) => reject(Why::UnknownKey),
            },
            (_, Some(_)) => reject(Why::UnknownKey),
        }
    }
    memory
}

/// Reads one object of a pre-46 `Books` array.
///
/// 46.3 converts these through the `Props` string, which drops an explicit
/// `"IsSupportedWidePage": false`. The explicit value is kept here and the
/// difference is counted in `kept_wide_off`.
pub fn from_legacy_book(
    book: &Map<String, Value>,
    file: &str,
    at: &str,
    report: &mut Report,
    kept_wide_off: &mut usize,
) -> Memory {
    let mut memory = blank("");
    let setting = &mut memory.setting;
    for (name, value) in book {
        let mut reject = |why| report.unmapped(file, format!("{at}.{name}"), value, why);
        let flag = |target: &mut bool, reject: &mut dyn FnMut(Why)| match value.as_bool() {
            Some(on) => *target = on,
            None => reject(Why::WrongType {
                expected: "a boolean",
            }),
        };
        match name.as_str() {
            "Path" => {}
            "Page" => match value.as_str() {
                Some(page) => setting.page = page.to_owned(),
                None => reject(Why::WrongType {
                    expected: "a string",
                }),
            },
            "PageMode" => match value.as_str().and_then(page_mode) {
                Some(mode) => setting.page_mode = mode,
                None => reject(Why::UnknownEnumValue {
                    fallback: "SinglePage".into(),
                }),
            },
            "BookReadOrder" => match value.as_str().and_then(read_order) {
                Some(order) => setting.read_order = order,
                None => reject(Why::UnknownEnumValue {
                    fallback: "RightToLeft".into(),
                }),
            },
            "IsSupportedDividePage" => flag(&mut setting.divide_page, &mut reject),
            "IsSupportedSingleFirstPage" => flag(&mut setting.single_first_page, &mut reject),
            "IsSupportedSingleLastPage" => flag(&mut setting.single_last_page, &mut reject),
            "IsSupportedWidePage" => {
                flag(&mut setting.wide_page, &mut reject);
                if !setting.wide_page {
                    *kept_wide_off += 1;
                }
            }
            "IsRecursiveFolder" => flag(&mut setting.recursive_folder, &mut reject),
            "SortMode" => match value.as_str().and_then(sort_mode) {
                Some(mode) => setting.sort_mode = mode,
                None => reject(Why::UnknownEnumValue {
                    fallback: "FileName".into(),
                }),
            },
            "SortSeed" => match value.as_i64().and_then(|seed| i32::try_from(seed).ok()) {
                Some(seed) => memory.sort_seed = seed,
                None => reject(Why::WrongType {
                    expected: "a 32-bit integer",
                }),
            },
            "AutoRotate" => match value.as_str().and_then(auto_rotate) {
                Some(rotate) => setting.auto_rotate = rotate,
                None => reject(Why::UnknownEnumValue {
                    fallback: "None".into(),
                }),
            },
            "BaseScale" => match value.as_f64() {
                Some(scale) if positive_number(scale) => setting.base_scale = scale,
                Some(_) => reject(INVALID_SCALE),
                None => reject(Why::WrongType {
                    expected: "a number",
                }),
            },
            "EffectProfileId" => match value.as_i64().and_then(|id| i32::try_from(id).ok()) {
                Some(id) => setting.effect_profile_id = id,
                None => reject(Why::WrongType {
                    expected: "a 32-bit integer",
                }),
            },
            _ => reject(Why::UnknownKey),
        }
    }
    memory
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn props_tokens_set_fields_and_absent_tokens_keep_blank_values() {
        let mut report = Report::default();
        let memory = from_props(
            "ch1\\004.jpg",
            Some(
                "WidePage LeftToRight IsDivide IsSingleFirst IsSingleLast IsRecursive Sort=TimeStampDescending Rot=ForcedLeft Base=1.25 Seed=77 Fx=2",
            ),
            "History.json",
            "Items[0]",
            &mut report,
        );
        assert_eq!(
            memory,
            Memory {
                setting: BookSetting {
                    page: "ch1\\004.jpg".into(),
                    page_mode: PageMode::WidePage,
                    read_order: ReadOrder::LeftToRight,
                    divide_page: true,
                    single_first_page: true,
                    single_last_page: true,
                    wide_page: true,
                    recursive_folder: true,
                    sort_mode: PageSortMode::TimeStampDescending,
                    auto_rotate: AutoRotate::ForcedLeft,
                    base_scale: 1.25,
                    effect_profile_id: 2,
                },
                sort_seed: 77,
            }
        );
        assert!(report.unmapped.is_empty());
    }

    #[test]
    fn empty_props_read_as_file_name_order_with_wide_pages_on() {
        let mut report = Report::default();
        let memory = from_props("", None, "History.json", "Items[0]", &mut report);
        assert_eq!(memory.setting.sort_mode, PageSortMode::FileName);
        assert!(memory.setting.wide_page);
        assert_eq!(
            from_props("", Some("IsWide,SinglePage"), "f", "a", &mut report),
            memory
        );
    }

    #[test]
    fn bad_tokens_are_reported_and_leave_the_field_blank() {
        let mut report = Report::default();
        let memory = from_props(
            "",
            Some("Sort=Sideways Rot=Up Base=big Seed=x Fx=y Shiny Zoom=2"),
            "History.json",
            "Items[3]",
            &mut report,
        );
        assert_eq!(memory, blank(""));
        let whys: Vec<_> = report
            .unmapped
            .iter()
            .map(|unmapped| unmapped.why.clone())
            .collect();
        assert_eq!(
            whys,
            [
                Why::UnknownEnumValue {
                    fallback: "FileName".into()
                },
                Why::UnknownEnumValue {
                    fallback: "None".into()
                },
                Why::WrongType {
                    expected: "a number"
                },
                Why::WrongType {
                    expected: "an integer"
                },
                Why::WrongType {
                    expected: "an integer"
                },
                Why::UnknownKey,
                Why::UnknownKey,
            ]
        );
        assert_eq!(report.unmapped[0].at, "Items[3] Props");
    }

    #[test]
    fn legacy_book_objects_keep_an_explicit_wide_page_off() {
        let mut report = Report::default();
        let mut kept = 0;
        let book = json!({
            "Path": "D:\\a.zip", "Page": "003.jpg", "PageMode": "WidePage", "BookReadOrder": "LeftToRight",
            "IsSupportedDividePage": true, "IsSupportedSingleFirstPage": true, "IsSupportedSingleLastPage": true,
            "IsSupportedWidePage": false, "IsRecursiveFolder": true, "SortMode": "Random", "SortSeed": 9,
            "AutoRotate": "Right", "BaseScale": 0.5, "EffectProfileId": 1
        });
        let memory = from_legacy_book(
            book.as_object().unwrap(),
            "History.json",
            "Books[0]",
            &mut report,
            &mut kept,
        );
        assert_eq!(
            memory,
            Memory {
                setting: BookSetting {
                    page: "003.jpg".into(),
                    page_mode: PageMode::WidePage,
                    read_order: ReadOrder::LeftToRight,
                    divide_page: true,
                    single_first_page: true,
                    single_last_page: true,
                    wide_page: false,
                    recursive_folder: true,
                    sort_mode: PageSortMode::Random,
                    auto_rotate: AutoRotate::Right,
                    base_scale: 0.5,
                    effect_profile_id: 1,
                },
                sort_seed: 9,
            }
        );
        assert_eq!(kept, 1);
        assert!(report.unmapped.is_empty());
    }

    #[test]
    fn legacy_book_objects_report_each_bad_member() {
        let mut report = Report::default();
        let book = json!({
            "Page": 3, "PageMode": "Triple", "BookReadOrder": 1, "IsSupportedDividePage": "yes",
            "SortMode": "Sideways", "SortSeed": 5_000_000_000_i64, "AutoRotate": "Up", "BaseScale": "big",
            "EffectProfileId": 1.5, "LastAccessTime": "2020-01-01T00:00:00+09:00"
        });
        let memory = from_legacy_book(
            book.as_object().unwrap(),
            "Bookmark.json",
            "Books[1]",
            &mut report,
            &mut 0,
        );
        assert_eq!(memory, blank(""));
        assert_eq!(report.unmapped.len(), 10);
        assert_eq!(report.unmapped[9].why, Why::UnknownKey);
        assert_eq!(report.unmapped[9].at, "Books[1].LastAccessTime");
    }

    #[test]
    fn every_upstream_enumeration_name_maps_to_its_variant() {
        let sort = [
            ("FileName", PageSortMode::FileName),
            ("FileNameDescending", PageSortMode::FileNameDescending),
            ("FileType", PageSortMode::FileType),
            ("FileTypeDescending", PageSortMode::FileTypeDescending),
            ("TimeStamp", PageSortMode::TimeStamp),
            ("TimeStampDescending", PageSortMode::TimeStampDescending),
            ("Size", PageSortMode::Size),
            ("SizeDescending", PageSortMode::SizeDescending),
            ("Entry", PageSortMode::Entry),
            ("EntryDescending", PageSortMode::EntryDescending),
            ("Random", PageSortMode::Random),
        ];
        for (name, expected) in sort {
            assert_eq!(sort_mode(name), Some(expected));
        }
        let rotate = [
            ("None", AutoRotate::None),
            ("Left", AutoRotate::Left),
            ("Right", AutoRotate::Right),
            ("ForcedLeft", AutoRotate::ForcedLeft),
            ("ForcedRight", AutoRotate::ForcedRight),
        ];
        for (name, expected) in rotate {
            assert_eq!(auto_rotate(name), Some(expected));
        }
        assert_eq!(page_mode("SinglePage"), Some(PageMode::SinglePage));
        assert_eq!(read_order("RightToLeft"), Some(ReadOrder::RightToLeft));
        assert_eq!((sort_mode("entry"), auto_rotate("left")), (None, None));
    }
}
