//! Version 1 representations for the data embedded in SQLite rows.

use std::{
    ffi::OsString,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

use lt_core::{
    book_setting::{AutoRotate, BookSetting, PageMode, PageSortMode, ReadOrder},
    locator::{
        ContainerStep, FileId, FileStamp, OccurrenceLocator, PageEvidence, PageLocator,
        PageSelector, RootLocator,
    },
    spread::Half,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

#[derive(Serialize, Deserialize)]
#[serde(remote = "BookSetting")]
pub(super) struct Setting {
    page: String,
    #[serde(with = "PageModeData")]
    page_mode: PageMode,
    #[serde(with = "ReadOrderData")]
    read_order: ReadOrder,
    divide_page: bool,
    single_first_page: bool,
    single_last_page: bool,
    wide_page: bool,
    recursive_folder: bool,
    #[serde(with = "PageSortModeData")]
    sort_mode: PageSortMode,
    #[serde(with = "AutoRotateData")]
    auto_rotate: AutoRotate,
    base_scale: f64,
    effect_profile_id: i32,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "PageMode")]
enum PageModeData {
    SinglePage,
    WidePage,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "ReadOrder")]
enum ReadOrderData {
    RightToLeft,
    LeftToRight,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "PageSortMode")]
enum PageSortModeData {
    FileName,
    FileNameDescending,
    FileType,
    FileTypeDescending,
    TimeStamp,
    TimeStampDescending,
    Size,
    SizeDescending,
    Entry,
    EntryDescending,
    Random,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "AutoRotate")]
enum AutoRotateData {
    None,
    Left,
    Right,
    ForcedLeft,
    ForcedRight,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Half")]
enum HalfData {
    Left,
    Right,
}

#[derive(Serialize, Deserialize)]
struct Side(#[serde(with = "HalfData")] Half);

/// The displayed half of a divided page, absent for a whole page.
pub(super) mod displayed_half {
    use super::*;

    pub(in crate::store) fn serialize<S: Serializer>(
        value: &Option<Half>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.map(Side).serialize(serializer)
    }

    pub(in crate::store) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Half>, D::Error> {
        Ok(Option::<Side>::deserialize(deserializer)?.map(|Side(half)| half))
    }
}

/// A page locator as a page mark stores it.
#[derive(Serialize, Deserialize)]
pub(crate) struct StoredLocator(#[serde(with = "Locator")] pub(crate) PageLocator);

/// Filesystem evidence as a verified location and the file-operation journal
/// store it.
#[derive(Serialize, Deserialize)]
pub(crate) struct StoredStamp(#[serde(with = "Stamp")] pub(crate) FileStamp);

#[derive(Serialize, Deserialize)]
#[serde(remote = "PageLocator")]
pub(super) struct Locator {
    #[serde(with = "Root")]
    root: RootLocator,
    #[serde(with = "Occurrence")]
    occurrence: OccurrenceLocator,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "RootLocator")]
struct Root {
    #[serde(with = "native_path")]
    path: PathBuf,
    #[serde(with = "Stamp")]
    stamp: FileStamp,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "OccurrenceLocator")]
struct Occurrence {
    #[serde(with = "Selector")]
    selector: PageSelector,
    #[serde(with = "evidence")]
    evidence: PageEvidence,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "ContainerStep")]
enum ContainerStepData {
    File(#[serde(with = "native_path")] PathBuf),
    Member { raw_name: Arc<[u8]>, duplicate: u32 },
}

#[derive(Serialize, Deserialize)]
struct ContainerStepValue(#[serde(with = "ContainerStepData")] ContainerStep);

mod container_steps {
    use super::*;

    pub(super) fn serialize<S: Serializer>(
        value: &Arc<[ContainerStep]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let items: Vec<ContainerStepValue> =
            value.iter().cloned().map(ContainerStepValue).collect();
        items.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Arc<[ContainerStep]>, D::Error> {
        let items = Vec::<ContainerStepValue>::deserialize(deserializer)?;
        Ok(items
            .into_iter()
            .map(|ContainerStepValue(step)| step)
            .collect())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "PageSelector")]
enum Selector {
    Loose,
    File(#[serde(with = "native_path")] PathBuf),
    Member {
        raw_name: Arc<[u8]>,
        duplicate: u32,
    },
    Nested {
        #[serde(with = "container_steps")]
        containers: Arc<[ContainerStep]>,
        raw_name: Arc<[u8]>,
        duplicate: u32,
    },
}

#[derive(Serialize, Deserialize)]
struct StampValue(#[serde(with = "Stamp")] FileStamp);

mod optional_stamp {
    use super::*;

    pub(super) fn serialize<S: Serializer>(
        value: &Option<FileStamp>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.map(StampValue).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<FileStamp>, D::Error> {
        Ok(Option::<StampValue>::deserialize(deserializer)?.map(|StampValue(stamp)| stamp))
    }
}

#[derive(Serialize, Deserialize)]
enum Evidence {
    File(#[serde(with = "Stamp")] FileStamp),
    Member {
        size: Option<u64>,
        digest: Option<[u8; 32]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zip_header: Option<(u64, u32)>,
    },
    NestedMember {
        #[serde(with = "optional_stamp")]
        archive: Option<FileStamp>,
        size: Option<u64>,
        digest: Option<[u8; 32]>,
    },
}

mod evidence {
    use super::*;

    pub(super) fn serialize<S: Serializer>(
        value: &PageEvidence,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let evidence = match *value {
            PageEvidence::File(stamp) => Evidence::File(stamp),
            PageEvidence::Member { size, digest } => Evidence::Member {
                size,
                digest,
                zip_header: None,
            },
            PageEvidence::ZipMember {
                size,
                header_offset,
                crc32,
            } => Evidence::Member {
                size: Some(size),
                digest: None,
                zip_header: Some((header_offset, crc32)),
            },
            PageEvidence::NestedMember {
                archive,
                size,
                digest,
            } => Evidence::NestedMember {
                archive,
                size,
                digest,
            },
        };
        evidence.serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PageEvidence, D::Error> {
        Ok(match Evidence::deserialize(deserializer)? {
            Evidence::File(stamp) => PageEvidence::File(stamp),
            Evidence::Member {
                size: Some(size),
                digest: None,
                zip_header: Some((header_offset, crc32)),
            } => PageEvidence::ZipMember {
                size,
                header_offset,
                crc32,
            },
            Evidence::Member { size, digest, .. } => PageEvidence::Member { size, digest },
            Evidence::NestedMember {
                archive,
                size,
                digest,
            } => PageEvidence::NestedMember {
                archive,
                size,
                digest,
            },
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "FileStamp")]
struct Stamp {
    #[serde(with = "file_id")]
    id: Option<FileId>,
    links: Option<u64>,
    size: u64,
    #[serde(with = "modified_time")]
    modified: Option<SystemTime>,
    changed: Option<(i64, i64)>,
}

mod file_id {
    use super::*;

    pub(super) fn serialize<S: Serializer>(
        value: &Option<FileId>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.map(|id| (id.volume, id.file)).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<FileId>, D::Error> {
        Ok(Option::<(u64, u64)>::deserialize(deserializer)?
            .map(|(volume, file)| FileId { volume, file }))
    }
}

mod modified_time {
    use super::*;

    pub(super) fn serialize<S: Serializer>(
        value: &Option<SystemTime>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value
            .map(|time| match time.duration_since(SystemTime::UNIX_EPOCH) {
                Ok(duration) => (false, duration),
                Err(before) => (true, before.duration()),
            })
            .serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<SystemTime>, D::Error> {
        Option::<(bool, Duration)>::deserialize(deserializer)?
            .map(|(before, duration)| {
                let epoch = SystemTime::UNIX_EPOCH;
                let time = if before {
                    epoch.checked_sub(duration)
                } else {
                    epoch.checked_add(duration)
                };
                time.ok_or_else(|| D::Error::custom("file stamp time is out of range"))
            })
            .transpose()
    }
}

mod native_path {
    use std::path::Path;

    use super::*;

    pub(super) fn serialize<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
        path.as_os_str().serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PathBuf, D::Error> {
        OsString::deserialize(deserializer).map(PathBuf::from)
    }
}
