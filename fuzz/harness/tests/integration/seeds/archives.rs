//! ZIP archives and NeeView backups: valid layouts, then directories and
//! headers that lie, bombs that expand far past their size, and names that
//! try to leave the archive.

use std::path::Path;

use lt_provider_zip::builder::{Storage, Zip64};

use crate::seeds::{Seeds, find, patch, zip, zip_with};

/// Field offsets inside a central directory entry and the end record.
const CENTRAL: &[u8] = b"PK\x01\x02";
const LOCAL: &[u8] = b"PK\x03\x04";
const END: &[u8] = b"PK\x05\x06";
const CENTRAL_FLAGS: usize = 8;
const CENTRAL_METHOD: usize = 10;
const CENTRAL_CRC: usize = 16;
const CENTRAL_UNCOMPRESSED: usize = 24;
const CENTRAL_OFFSET: usize = 42;
const LOCAL_FLAGS: usize = 6;
const LOCAL_METHOD: usize = 8;

fn page() -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend([0x42; 40]);
    png
}

/// Rewrites a field of the `nth` central directory entry.
fn central(archive: &mut [u8], nth: usize, field: usize, value: &[u8]) {
    let at = find(archive, CENTRAL, nth);
    patch(archive, at + field, value);
}

pub(crate) fn zips(seeds: &mut Seeds<'_>) {
    let page = page();
    let text = b"Leafturn fuzz seed\n".repeat(8);
    let pages: [(&[u8], Storage, &[u8]); 3] = [
        (b"page01.png", Storage::Stored, &page),
        (b"page02.png", Storage::Stored, &page),
        (b"ComicInfo.xml", Storage::Deflated, &text),
    ];
    seeds.accepted("cbz-stored-pages", zip(&pages));
    seeds.accepted(
        "zip64-records-everywhere",
        zip_with(&pages, &[0, 1, 2], Zip64::Always),
    );
    seeds.accepted(
        "utf8-and-shift-jis-names",
        zip(&[
            ("日本語/表紙.png".as_bytes(), Storage::Stored, &page),
            (b"\x95\\\x8e\x86/\x82\xa0.png", Storage::Deflated, &page),
        ]),
    );
    seeds.accepted(
        "names-that-leave-the-archive",
        zip(&[
            (b"../../etc/passwd", Storage::Stored, b"root"),
            (b"/absolute.png", Storage::Stored, &page),
            (b"C:\\Windows\\system.ini", Storage::Deflated, &text),
            (b"dup.png", Storage::Stored, &page),
            (b"dup.png", Storage::Stored, &page),
            (b"folder/", Storage::Stored, b""),
            (b"", Storage::Stored, b"nameless"),
        ]),
    );
    // 8 MiB of zeros in a few kilobytes; members are read up to 1 MiB.
    seeds.accepted(
        "bomb-deflate-8mib-of-zeros",
        zip(&[(b"bomb.png", Storage::Deflated, &vec![0; 8 << 20])]),
    );
    // Sixty-four directory entries share one compressed 1 MiB member, the
    // overlapping-file bomb; the archive's inflation budget stops it.
    seeds.accepted(
        "bomb-64-entries-share-one-member",
        zip_with(
            &[(b"shared.png", Storage::Deflated, &vec![0; 1 << 20])],
            &[0; 64],
            Zip64::Auto,
        ),
    );
    let lying = || zip(&[(b"lie.txt", Storage::Deflated, &text)]);
    let declared = u32::try_from(text.len()).unwrap();
    let mut short = lying();
    central(
        &mut short,
        0,
        CENTRAL_UNCOMPRESSED,
        &(declared / 2).to_le_bytes(),
    );
    seeds.accepted("member-longer-than-declared", short);
    let mut long = lying();
    central(
        &mut long,
        0,
        CENTRAL_UNCOMPRESSED,
        &(declared * 2).to_le_bytes(),
    );
    seeds.accepted("member-shorter-than-declared", long);
    let mut crc = lying();
    central(&mut crc, 0, CENTRAL_CRC, &0xDEAD_BEEF_u32.to_le_bytes());
    seeds.accepted("member-crc-mismatch", crc);
    let mut offset = lying();
    central(
        &mut offset,
        0,
        CENTRAL_OFFSET,
        &0x7FFF_FFFF_u32.to_le_bytes(),
    );
    seeds.accepted("local-header-offset-past-the-end", offset);
    let mut methods = zip(&pages);
    central(&mut methods, 0, CENTRAL_FLAGS, &1_u16.to_le_bytes());
    patch(&mut methods, LOCAL_FLAGS, &1_u16.to_le_bytes());
    central(&mut methods, 1, CENTRAL_METHOD, &12_u16.to_le_bytes());
    let second = find(&methods, LOCAL, 1);
    patch(&mut methods, second + LOCAL_METHOD, &12_u16.to_le_bytes());
    seeds.accepted("encrypted-and-bzip2-members", methods);
    seeds.accepted("empty-archive", zip(&[]));

    let whole = zip(&pages);
    let directory = find(&whole, CENTRAL, 0);
    seeds.rejected(
        "central-directory-truncated",
        whole[..directory + 30].to_vec(),
    );
    let mut count = whole.clone();
    let end = find(&count, END, 0);
    patch(&mut count, end + 8, &[0xFE, 0xFF, 0xFE, 0xFF]);
    seeds.rejected("end-record-claims-65534-entries", count);
    let mut disks = whole.clone();
    patch(&mut disks, end + 4, &[1, 0, 1, 0]);
    seeds.rejected("multi-disk-archive", disks);
    let mut zip64 = zip_with(&pages, &[0, 1, 2], Zip64::Always);
    let locator = find(&zip64, b"PK\x06\x07", 0);
    patch(&mut zip64, locator + 8, &u64::MAX.to_le_bytes());
    seeds.rejected("zip64-locator-points-past-the-end", zip64);
    let mut prefixed = b"MZ self-extracting stub ".repeat(4);
    prefixed.extend(&whole);
    seeds.either("prefixed-like-a-self-extractor", prefixed);
    let mut comment = whole.clone();
    let comment_len = 22 + 4;
    patch(
        &mut comment,
        end + 20,
        &u16::try_from(comment_len).unwrap().to_le_bytes(),
    );
    comment.extend(END);
    comment.extend([0; 18]);
    comment.extend(b"tail");
    seeds.either("comment-hides-an-end-record", comment);
}

fn fixtures(profile: &str) -> Vec<(String, Vec<u8>)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/lt-settings/tests/fixtures")
        .join(profile);
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&root).expect("the fixture profile exists") {
        let entry = entry.expect("readable");
        let name = entry.file_name().into_string().expect("UTF-8 names");
        if entry.file_type().expect("readable").is_dir() {
            for file in std::fs::read_dir(entry.path()).expect("readable") {
                let file = file.expect("readable");
                let inner = file.file_name().into_string().expect("UTF-8 names");
                // NeeView's exporter joins folder entries with a backslash.
                files.push((format!("{name}\\{inner}"), lf(&file.path())));
            }
        } else {
            files.push((name, lf(&entry.path())));
        }
    }
    files.sort();
    files
}

/// A text fixture with LF line ends, as the repository stores it; a Windows
/// checkout may have converted them, and the seeds must be the same bytes on
/// every platform.
pub(crate) fn lf(path: &Path) -> Vec<u8> {
    let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut out = Vec::with_capacity(bytes.len());
    for (i, &byte) in bytes.iter().enumerate() {
        if byte != b'\r' || bytes.get(i + 1) != Some(&b'\n') {
            out.push(byte);
        }
    }
    out
}

/// The files of a fixture profile, as NeeView names them in a backup.
pub(crate) fn profile_files(profile: &str) -> Vec<(String, Vec<u8>)> {
    fixtures(profile)
}

fn backup(files: &[(String, Vec<u8>)], storage: Storage) -> Vec<u8> {
    let members: Vec<(&[u8], Storage, &[u8])> = files
        .iter()
        .map(|(name, bytes)| (name.as_bytes(), storage, bytes.as_slice()))
        .collect();
    zip(&members)
}

pub(crate) fn backups(seeds: &mut Seeds<'_>) {
    let current = profile_files("neeview-46.3");
    seeds.accepted(
        "current-profile-deflated",
        backup(&current, Storage::Deflated),
    );
    seeds.accepted(
        "legacy-profile-stored",
        backup(&profile_files("neeview-legacy"), Storage::Stored),
    );
    let mut strange = current.clone();
    strange.push(("..\\..\\UserSetting.json".into(), b"{}".to_vec()));
    strange.push(("/History.json".into(), b"{}".to_vec()));
    strange.push(("Playlists\\..\\..\\evil.nvpls".into(), b"{}".to_vec()));
    strange.push((
        "History.json".into(),
        b"{ \"Format\": \"NeeView.History/46.3.0\" }".to_vec(),
    ));
    seeds.either(
        "names-that-leave-the-profile",
        backup(&strange, Storage::Deflated),
    );
    // A UserSetting.json of 2 MiB, nearly all spaces, in about 2 KiB.
    let mut padded = b"{ \"Format\": \"NeeView/46.3.0\",".to_vec();
    padded.resize(2 << 20, b' ');
    padded.extend(b"\"Config\": {} }");
    seeds.accepted(
        "bomb-user-setting-2mib-of-spaces",
        backup(&[("UserSetting.json".into(), padded)], Storage::Deflated),
    );
    // History lists of bare numbers, two bytes a value, each one reported:
    // a million fit the harness's limits and are listed only in part; five
    // million expand past them.
    for (name, values, verdict) in [
        ("bomb-history-of-a-million-numbers", 1 << 20, true),
        ("bomb-history-past-the-file-limit", 5 << 20, false),
    ] {
        let mut history = b"{\"Format\":\"NeeView.History/46.3.0\",\"Items\":[".to_vec();
        history.extend(b"0,".repeat(values - 1));
        history.extend(b"0]}");
        let archive = backup(&[("History.json".into(), history)], Storage::Deflated);
        if verdict {
            seeds.accepted(name, archive);
        } else {
            seeds.rejected(name, archive);
        }
    }
    // 250 directory entries share one deflated 2 MiB playlist, which each
    // inflates again; the total limit stops them.
    seeds.rejected(
        "bomb-250-entries-share-one-playlist",
        zip_with(
            &[(
                b"Playlists\\shared.nvpls",
                Storage::Deflated,
                &vec![b' '; 2 << 20],
            )],
            &[0; 250],
            Zip64::Auto,
        ),
    );
    let mut shifted = b"junk before the archive".to_vec();
    shifted.extend(backup(&current, Storage::Stored));
    seeds.rejected("archive-shifted-by-a-prefix", shifted);
    let mut crc = backup(&current, Storage::Stored);
    central(&mut crc, 0, CENTRAL_CRC, &0_u32.to_le_bytes());
    let local = find(&crc, LOCAL, 0);
    patch(&mut crc, local + 14, &0_u32.to_le_bytes());
    seeds.rejected("member-crc-mismatch", crc);
    seeds.rejected("not-a-zip", b"NeeView backup? no\n".to_vec());
}
