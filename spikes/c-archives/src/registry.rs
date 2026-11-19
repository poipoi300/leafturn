//! Backend identifiers and the settings each one is measured with.

use crate::backend::Backend;
use crate::backend::own_zip::OwnZip;
use crate::backend::sevenz::SevenzRust;
use crate::backend::zip_crate::ZipCrate;

/// Identifiers [`backend`] accepts in this build.
pub fn ids() -> Vec<&'static str> {
    let mut ids = vec![
        "own-zip",
        "zip-crate",
        "sevenz-rust2",
        "sevenz-rust2-t2",
        "sevenz-rust2-t4",
        "sevenz-rust2-mt",
    ];
    if cfg!(feature = "libarchive") {
        ids.extend([
            "libarchive",
            "libarchive-cp932",
            "libarchive-8k",
            "libarchive-skip",
            "libarchive-index",
        ]);
    }
    ids
}

/// The backend named `id`, with the settings used throughout the report.
pub fn backend(id: &str) -> Option<Box<dyn Backend>> {
    Some(match id {
        "own-zip" => Box::new(OwnZip {
            budget: 512 << 20,
            names: lt_provider_zip::NamePolicy::Auto {
                fallback: encoding_rs::SHIFT_JIS,
            },
        }),
        "zip-crate" => Box::new(ZipCrate),
        "sevenz-rust2" => Box::new(SevenzRust {
            threads: 1,
            memory_limit_kib: 1 << 20,
        }),
        "sevenz-rust2-t2" => Box::new(SevenzRust {
            threads: 2,
            memory_limit_kib: 1 << 20,
        }),
        "sevenz-rust2-t4" => Box::new(SevenzRust {
            threads: 4,
            memory_limit_kib: 1 << 20,
        }),
        "sevenz-rust2-mt" => Box::new(SevenzRust {
            threads: 8,
            memory_limit_kib: 1 << 20,
        }),
        #[cfg(feature = "libarchive")]
        "libarchive" => Box::new(crate::backend::libarchive::Libarchive {
            header_charset: None,
            read_block: 64 * 1024,
            index_only: false,
            skip_unwanted: false,
        }),
        #[cfg(feature = "libarchive")]
        "libarchive-cp932" => Box::new(crate::backend::libarchive::Libarchive {
            header_charset: Some("CP932"),
            read_block: 64 * 1024,
            index_only: false,
            skip_unwanted: false,
        }),
        #[cfg(feature = "libarchive")]
        "libarchive-8k" => Box::new(crate::backend::libarchive::Libarchive {
            header_charset: Some("CP932"),
            read_block: 8 * 1024,
            index_only: false,
            skip_unwanted: false,
        }),
        #[cfg(feature = "libarchive")]
        "libarchive-skip" => Box::new(crate::backend::libarchive::Libarchive {
            header_charset: Some("CP932"),
            read_block: 64 * 1024,
            index_only: false,
            skip_unwanted: true,
        }),
        #[cfg(feature = "libarchive")]
        "libarchive-index" => Box::new(crate::backend::libarchive::Libarchive {
            header_charset: Some("CP932"),
            read_block: 64 * 1024,
            index_only: true,
            skip_unwanted: false,
        }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_id_resolves_to_a_backend_with_that_id_prefix() {
        for id in ids() {
            let backend = backend(id).unwrap_or_else(|| panic!("{id}"));
            assert!(id.starts_with(backend.id()), "{id} vs {}", backend.id());
        }
        assert!(backend("nope").is_none());
    }
}
