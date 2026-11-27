//! Deterministic synthetic ZIP / EPUB builder for tests and conformance suites.

use std::io::Write;

use crc32fast::Hasher;
use flate2::Compression;
use flate2::write::DeflateEncoder;

/// Compression storage for a fixture ZIP entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    /// Stored uncompressed (method 0).
    Stored,
    /// Deflate compressed (method 8).
    Deflated,
}

struct EntryRecord {
    name: Vec<u8>,
    flags: u16,
    method: u16,
    crc32: u32,
    compressed: u32,
    uncompressed: u32,
    offset: u32,
}

/// Builds raw ZIP / EPUB byte buffers deterministically in memory.
#[derive(Default)]
pub struct EpubZipBuilder {
    bytes: Vec<u8>,
    records: Vec<EntryRecord>,
}

impl EpubZipBuilder {
    /// Creates an empty ZIP buffer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Writes the canonical uncompressed `mimetype` entry (`application/epub+zip`).
    pub fn add_mimetype(&mut self) -> &mut Self {
        self.add_entry("mimetype", b"application/epub+zip", Storage::Stored, 0)
    }

    /// Adds a stored or deflated entry with explicit general-purpose `flags`.
    pub fn add_entry(
        &mut self,
        name: &str,
        data: &[u8],
        storage: Storage,
        flags: u16,
    ) -> &mut Self {
        let mut hasher = Hasher::new();
        hasher.update(data);
        let crc32 = hasher.finalize();

        let (method, payload): (u16, Vec<u8>) = match storage {
            Storage::Stored => (0, data.to_vec()),
            Storage::Deflated => {
                let mut encoder = DeflateEncoder::new(Vec::new(), Compression::fast());
                encoder.write_all(data).expect("vec write succeeds");
                (8, encoder.finish().expect("deflate finishes"))
            }
        };

        let offset = u32::try_from(self.bytes.len()).expect("fixture fits in u32");
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len()).expect("name fits in u16");
        let compressed = u32::try_from(payload.len()).expect("payload fits in u32");
        let uncompressed = u32::try_from(data.len()).expect("data fits in u32");

        self.bytes.extend_from_slice(b"PK\x03\x04");
        self.bytes.extend_from_slice(&20u16.to_le_bytes());
        self.bytes.extend_from_slice(&flags.to_le_bytes());
        self.bytes.extend_from_slice(&method.to_le_bytes());
        self.bytes.extend_from_slice(&0u16.to_le_bytes());
        self.bytes.extend_from_slice(&0u16.to_le_bytes());
        self.bytes.extend_from_slice(&crc32.to_le_bytes());
        self.bytes.extend_from_slice(&compressed.to_le_bytes());
        self.bytes.extend_from_slice(&uncompressed.to_le_bytes());
        self.bytes.extend_from_slice(&name_len.to_le_bytes());
        self.bytes.extend_from_slice(&0u16.to_le_bytes());
        self.bytes.extend_from_slice(name_bytes);
        self.bytes.extend_from_slice(&payload);

        self.records.push(EntryRecord {
            name: name_bytes.to_vec(),
            flags,
            method,
            crc32,
            compressed,
            uncompressed,
            offset,
        });
        self
    }

    /// Adds a deflated entry whose declared uncompressed size in the ZIP headers
    /// is forged (for zip-bomb tests).
    pub fn add_forged_deflate(&mut self, name: &str, data: &[u8], forged_size: u32) -> &mut Self {
        let mut hasher = Hasher::new();
        hasher.update(data);
        let crc32 = hasher.finalize();

        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(data).expect("vec write succeeds");
        let payload = encoder.finish().expect("deflate finishes");

        let offset = u32::try_from(self.bytes.len()).expect("fixture fits in u32");
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len()).expect("name fits in u16");
        let compressed = u32::try_from(payload.len()).expect("payload fits in u32");

        self.bytes.extend_from_slice(b"PK\x03\x04");
        self.bytes.extend_from_slice(&20u16.to_le_bytes());
        self.bytes.extend_from_slice(&0u16.to_le_bytes());
        self.bytes.extend_from_slice(&8u16.to_le_bytes());
        self.bytes.extend_from_slice(&0u16.to_le_bytes());
        self.bytes.extend_from_slice(&0u16.to_le_bytes());
        self.bytes.extend_from_slice(&crc32.to_le_bytes());
        self.bytes.extend_from_slice(&compressed.to_le_bytes());
        self.bytes.extend_from_slice(&forged_size.to_le_bytes());
        self.bytes.extend_from_slice(&name_len.to_le_bytes());
        self.bytes.extend_from_slice(&0u16.to_le_bytes());
        self.bytes.extend_from_slice(name_bytes);
        self.bytes.extend_from_slice(&payload);

        self.records.push(EntryRecord {
            name: name_bytes.to_vec(),
            flags: 0,
            method: 8,
            crc32,
            compressed,
            uncompressed: forged_size,
            offset,
        });
        self
    }

    /// Appends a ZIP64 central directory, ZIP64 EOCD record + locator, and EOCD
    /// using 32-bit sentinel fields so ZIP64 parsing paths are exercised on small fixtures.
    #[must_use]
    pub fn finish_zip64(mut self) -> Vec<u8> {
        let cd_offset = self.bytes.len() as u64;
        let mut cd = Vec::new();
        for rec in &self.records {
            let name_len = u16::try_from(rec.name.len()).expect("name fits in u16");
            let mut extra = Vec::new();
            extra.extend_from_slice(&1u16.to_le_bytes());
            extra.extend_from_slice(&28u16.to_le_bytes());
            extra.extend_from_slice(&u64::from(rec.uncompressed).to_le_bytes());
            extra.extend_from_slice(&u64::from(rec.compressed).to_le_bytes());
            extra.extend_from_slice(&u64::from(rec.offset).to_le_bytes());
            extra.extend_from_slice(&0u32.to_le_bytes());

            cd.extend_from_slice(b"PK\x01\x02");
            cd.extend_from_slice(&45u16.to_le_bytes());
            cd.extend_from_slice(&45u16.to_le_bytes());
            cd.extend_from_slice(&rec.flags.to_le_bytes());
            cd.extend_from_slice(&rec.method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&rec.crc32.to_le_bytes());
            cd.extend_from_slice(&u32::MAX.to_le_bytes());
            cd.extend_from_slice(&u32::MAX.to_le_bytes());
            cd.extend_from_slice(&name_len.to_le_bytes());
            cd.extend_from_slice(
                &u16::try_from(extra.len())
                    .expect("extra fits in u16")
                    .to_le_bytes(),
            );
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&u16::MAX.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&u32::MAX.to_le_bytes());
            cd.extend_from_slice(&rec.name);
            cd.extend_from_slice(&extra);
        }
        let cd_size = cd.len() as u64;
        let count = self.records.len() as u64;
        self.bytes.extend_from_slice(&cd);

        let zip64_eocd_offset = self.bytes.len() as u64;
        self.bytes.extend_from_slice(b"PK\x06\x06");
        self.bytes.extend_from_slice(&44u64.to_le_bytes());
        self.bytes.extend_from_slice(&45u16.to_le_bytes());
        self.bytes.extend_from_slice(&45u16.to_le_bytes());
        self.bytes.extend_from_slice(&0u32.to_le_bytes());
        self.bytes.extend_from_slice(&0u32.to_le_bytes());
        self.bytes.extend_from_slice(&count.to_le_bytes());
        self.bytes.extend_from_slice(&count.to_le_bytes());
        self.bytes.extend_from_slice(&cd_size.to_le_bytes());
        self.bytes.extend_from_slice(&cd_offset.to_le_bytes());

        self.bytes.extend_from_slice(b"PK\x06\x07");
        self.bytes.extend_from_slice(&0u32.to_le_bytes());
        self.bytes
            .extend_from_slice(&zip64_eocd_offset.to_le_bytes());
        self.bytes.extend_from_slice(&1u32.to_le_bytes());

        self.bytes.extend_from_slice(b"PK\x05\x06");
        self.bytes.extend_from_slice(&0u16.to_le_bytes());
        self.bytes.extend_from_slice(&0u16.to_le_bytes());
        self.bytes.extend_from_slice(&u16::MAX.to_le_bytes());
        self.bytes.extend_from_slice(&u16::MAX.to_le_bytes());
        self.bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        self.bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        self.bytes.extend_from_slice(&0u16.to_le_bytes());
        self.bytes
    }

    /// Appends the central directory and EOCD and returns the finished archive bytes.
    #[must_use]
    pub fn finish(mut self) -> Vec<u8> {
        let cd_offset = u32::try_from(self.bytes.len()).expect("cd offset fits in u32");
        let mut cd = Vec::new();
        for rec in &self.records {
            let name_len = u16::try_from(rec.name.len()).expect("name fits in u16");
            cd.extend_from_slice(b"PK\x01\x02");
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&rec.flags.to_le_bytes());
            cd.extend_from_slice(&rec.method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&rec.crc32.to_le_bytes());
            cd.extend_from_slice(&rec.compressed.to_le_bytes());
            cd.extend_from_slice(&rec.uncompressed.to_le_bytes());
            cd.extend_from_slice(&name_len.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&rec.offset.to_le_bytes());
            cd.extend_from_slice(&rec.name);
        }
        let cd_size = u32::try_from(cd.len()).expect("cd size fits in u32");
        let count = u16::try_from(self.records.len()).expect("count fits in u16");
        self.bytes.extend_from_slice(&cd);
        self.bytes.extend_from_slice(b"PK\x05\x06");
        self.bytes.extend_from_slice(&0u16.to_le_bytes());
        self.bytes.extend_from_slice(&0u16.to_le_bytes());
        self.bytes.extend_from_slice(&count.to_le_bytes());
        self.bytes.extend_from_slice(&count.to_le_bytes());
        self.bytes.extend_from_slice(&cd_size.to_le_bytes());
        self.bytes.extend_from_slice(&cd_offset.to_le_bytes());
        self.bytes.extend_from_slice(&0u16.to_le_bytes());
        self.bytes
    }
}

/// Standard `META-INF/container.xml` pointing to `opf_path`.
#[must_use]
pub fn container_xml(opf_path: &str) -> Vec<u8> {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="{opf_path}" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#
    )
    .into_bytes()
}
