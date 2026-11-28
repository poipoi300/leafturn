//! The document types Leafturn advertises to desktop shells.

use std::path::Path;

pub mod linux;
pub mod macos;
pub mod windows;

/// How the reader treats an associated document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssociationKind {
    /// An image folder.
    Folder,
    /// An archive read as a book.
    Archive,
    /// A standalone image.
    Image,
}

/// A macOS Uniform Type Identifier and its optional import declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MacosType {
    /// The identifier advertised to Launch Services.
    pub identifier: &'static str,
    /// The parent UTI to use when importing this type, if needed.
    pub imported_conformance: Option<&'static str>,
}

const fn standard(identifier: &'static str) -> MacosType {
    MacosType {
        identifier,
        imported_conformance: None,
    }
}

const fn imported(identifier: &'static str, parent: &'static str) -> MacosType {
    MacosType {
        identifier,
        imported_conformance: Some(parent),
    }
}

/// Shell metadata for one document type, including its aliases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocumentType {
    /// Stable catalog identifier.
    pub id: &'static str,
    /// Human-readable document type name.
    pub description: &'static str,
    /// How the reader opens it.
    pub kind: AssociationKind,
    /// Lowercase filename extensions without leading dots.
    pub extensions: &'static [&'static str],
    /// MIME types, with the primary type first.
    pub mime_types: &'static [&'static str],
    /// macOS document type.
    pub macos: MacosType,
    /// Windows ProgID. Folders have no file extension to register.
    pub windows_prog_id: Option<&'static str>,
}

const fn document(
    id: &'static str,
    description: &'static str,
    kind: AssociationKind,
    extensions: &'static [&'static str],
    mime_types: &'static [&'static str],
    macos: MacosType,
    windows_prog_id: Option<&'static str>,
) -> DocumentType {
    DocumentType {
        id,
        description,
        kind,
        extensions,
        mime_types,
        macos,
        windows_prog_id,
    }
}

use AssociationKind::{Archive, Folder, Image};

const TYPES: &[DocumentType] = &[
    document(
        "folder",
        "Image Folder",
        Folder,
        &[],
        &["inode/directory"],
        standard("public.folder"),
        None,
    ),
    document(
        "zip",
        "ZIP Archive",
        Archive,
        &["zip"],
        &["application/zip"],
        standard("public.zip-archive"),
        Some("Leafturn.Archive.ZIP"),
    ),
    document(
        "cbz",
        "ZIP Comic Book",
        Archive,
        &["cbz"],
        &["application/vnd.comicbook+zip", "application/x-cbz"],
        imported("io.github.poipoi300.leafturn.cbz", "public.zip-archive"),
        Some("Leafturn.Archive.CBZ"),
    ),
    document(
        "cbr",
        "RAR Comic Book",
        Archive,
        &["cbr"],
        &["application/vnd.comicbook-rar", "application/x-cbr"],
        imported("io.github.poipoi300.leafturn.cbr", "com.rarlab.rar-archive"),
        Some("Leafturn.Archive.CBR"),
    ),
    document(
        "rar",
        "RAR Archive",
        Archive,
        &["rar"],
        &["application/vnd.rar", "application/x-rar"],
        imported("com.rarlab.rar-archive", "public.archive"),
        Some("Leafturn.Archive.RAR"),
    ),
    document(
        "7z",
        "7-Zip Archive",
        Archive,
        &["7z"],
        &["application/x-7z-compressed"],
        imported("org.7-zip.7-zip-archive", "public.archive"),
        Some("Leafturn.Archive.7Z"),
    ),
    document(
        "cb7",
        "7-Zip Comic Book",
        Archive,
        &["cb7"],
        &["application/x-cb7"],
        imported(
            "io.github.poipoi300.leafturn.cb7",
            "org.7-zip.7-zip-archive",
        ),
        Some("Leafturn.Archive.CB7"),
    ),
    document(
        "tar",
        "TAR Archive",
        Archive,
        &["tar"],
        &["application/x-tar"],
        standard("public.tar-archive"),
        Some("Leafturn.Archive.TAR"),
    ),
    document(
        "cbt",
        "TAR Comic Book",
        Archive,
        &["cbt"],
        &["application/x-cbt"],
        imported("io.github.poipoi300.leafturn.cbt", "public.tar-archive"),
        Some("Leafturn.Archive.CBT"),
    ),
    document(
        "lha",
        "LHA Archive",
        Archive,
        &["lha", "lzh"],
        &["application/x-lha", "application/x-lzh-compressed"],
        imported("io.github.poipoi300.leafturn.lha", "public.archive"),
        Some("Leafturn.Archive.LHA"),
    ),
    document(
        "png",
        "PNG Image",
        Image,
        &["png"],
        &["image/png"],
        standard("public.png"),
        Some("Leafturn.Image.PNG"),
    ),
    document(
        "jpeg",
        "JPEG Image",
        Image,
        &["jpg", "jpeg"],
        &["image/jpeg"],
        standard("public.jpeg"),
        Some("Leafturn.Image.JPEG"),
    ),
    document(
        "gif",
        "GIF Image",
        Image,
        &["gif"],
        &["image/gif"],
        standard("com.compuserve.gif"),
        Some("Leafturn.Image.GIF"),
    ),
    document(
        "bmp",
        "Bitmap Image",
        Image,
        &["bmp"],
        &["image/bmp"],
        standard("com.microsoft.bmp"),
        Some("Leafturn.Image.BMP"),
    ),
    document(
        "tiff",
        "TIFF Image",
        Image,
        &["tif", "tiff"],
        &["image/tiff"],
        standard("public.tiff"),
        Some("Leafturn.Image.TIFF"),
    ),
    document(
        "webp",
        "WebP Image",
        Image,
        &["webp"],
        &["image/webp"],
        standard("org.webmproject.webp"),
        Some("Leafturn.Image.WEBP"),
    ),
    document(
        "ico",
        "Windows Icon",
        Image,
        &["ico"],
        &["image/vnd.microsoft.icon"],
        standard("com.microsoft.ico"),
        Some("Leafturn.Image.ICO"),
    ),
    document(
        "dds",
        "DirectDraw Surface Image",
        Image,
        &["dds"],
        &["image/vnd.ms-dds"],
        standard("com.microsoft.dds"),
        Some("Leafturn.Image.DDS"),
    ),
    document(
        "qoi",
        "Quite OK Image",
        Image,
        &["qoi"],
        &["image/qoi"],
        imported("io.github.poipoi300.leafturn.qoi", "public.image"),
        Some("Leafturn.Image.QOI"),
    ),
];

/// All document types in packaging order.
pub const fn catalog() -> &'static [DocumentType] {
    TYPES
}

/// All lowercase file extensions, without dots, in catalog order.
pub fn supported_extensions() -> impl Iterator<Item = &'static str> {
    catalog()
        .iter()
        .flat_map(|kind| kind.extensions.iter().copied())
}

/// All MIME types and aliases in catalog order.
pub fn supported_mime_types() -> impl Iterator<Item = &'static str> {
    catalog()
        .iter()
        .flat_map(|kind| kind.mime_types.iter().copied())
}

/// Look up an extension case-insensitively, with or without a leading dot.
pub fn document_type_for_extension(extension: &str) -> Option<&'static DocumentType> {
    let extension = extension.strip_prefix('.').unwrap_or(extension);
    catalog().iter().find(|document| {
        document
            .extensions
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(extension))
    })
}

/// Whether this is an existing directory or has an advertised file extension.
///
/// This checks the name only for files, so it also works on paths that have
/// yet to be opened. It does not inspect the contents of a file.
pub fn is_supported_path(path: &Path) -> bool {
    path.is_dir()
        || path
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(document_type_for_extension)
            .is_some()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn catalog_keys_and_aliases_are_unique() {
        let extensions: Vec<_> = supported_extensions().collect();
        assert_eq!(
            extensions,
            [
                "zip", "cbz", "cbr", "rar", "7z", "cb7", "tar", "cbt", "lha", "lzh", "png", "jpg",
                "jpeg", "gif", "bmp", "tif", "tiff", "webp", "ico", "dds", "qoi"
            ]
        );
        let mut ids = BTreeSet::new();
        let mut utis = BTreeSet::new();
        let mut prog_ids = BTreeSet::new();
        for ty in catalog() {
            assert!(ids.insert(ty.id));
            assert!(utis.insert(ty.macos.identifier));
            if ty.macos.imported_conformance.is_some() {
                assert!(
                    !ty.macos.identifier.starts_with("public."),
                    "imported UTI `{}` must not use Apple's `public.` namespace",
                    ty.macos.identifier
                );
            }
            if let Some(prog_id) = ty.windows_prog_id {
                assert!(prog_ids.insert(prog_id));
            }
            assert_eq!(ty.kind == Folder, ty.extensions.is_empty());
            assert_eq!(ty.kind == Folder, ty.windows_prog_id.is_none());
        }
        assert_eq!(
            document_type_for_extension("dds").unwrap().macos,
            standard("com.microsoft.dds")
        );
        assert_eq!(
            document_type_for_extension("webp").unwrap().macos,
            standard("org.webmproject.webp")
        );
        let mime_types: Vec<_> = supported_mime_types().collect();
        assert_eq!(
            mime_types.len(),
            mime_types.iter().collect::<BTreeSet<_>>().len()
        );
    }

    #[test]
    fn paths_and_case_insensitive_aliases_resolve() {
        let jpeg = document_type_for_extension(".JpG").unwrap();
        assert_eq!(jpeg, document_type_for_extension("jpeg").unwrap());
        assert_eq!(jpeg.kind, Image);
        assert_eq!(document_type_for_extension("RAR").unwrap().kind, Archive);
        let directory = tempfile::tempdir().unwrap();
        assert!(is_supported_path(directory.path()));
        assert!(is_supported_path(&directory.path().join("-flag.CBZ")));
        assert!(!is_supported_path(&directory.path().join("book.exe")));
        assert!(!is_supported_path(&directory.path().join("no-extension")));
    }
}
