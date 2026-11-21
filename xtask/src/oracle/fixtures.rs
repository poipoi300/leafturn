//! Generate the books in the oracle guide, with identical image and archive bytes across hosts.

use std::fs;
use std::io::{self, Cursor};
use std::path::Path;
use std::process::Command;

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder, Rgb, RgbImage};
use lt_provider_zip::builder::{MemberSpec, Zip64, ZipBuilder};
use serde::Serialize;

use super::{Error, at, sha256};

pub(crate) const MANIFEST_SCHEMA: &str = "leafturn.oracle.fixtures/1";
pub(crate) const RED: Rgb<u8> = Rgb([255, 0, 0]);
pub(crate) const GREEN: Rgb<u8> = Rgb([0, 255, 0]);
pub(crate) const BLUE: Rgb<u8> = Rgb([0, 0, 255]);
const BLACK: Rgb<u8> = Rgb([0, 0, 0]);
const WHITE: Rgb<u8> = Rgb([255, 255, 255]);
const LEFT: Rgb<u8> = Rgb([200, 220, 255]);
const RIGHT: Rgb<u8> = Rgb([255, 220, 200]);

const PORTRAIT: (u32, u32) = (800, 1200);
const WIDE: (u32, u32) = (1600, 1200);
const SHORT: (u32, u32) = (1200, 800);
const SORT_NAMES: &[&str] = &[
    "1.png",
    "01.png",
    "001.png",
    "2.png",
    "10.png",
    "a1.png",
    "A1.png",
    "a01.png",
    "a2.png",
    "a10.png",
    "ａ１.png",
    "page-2.png",
    "page-10.png",
    "page_2.png",
    "b.PNG",
    "b.png.png",
];

#[derive(Serialize)]
struct Manifest {
    schema: &'static str,
    generator: String,
    books: Vec<Book>,
}

#[derive(Serialize)]
struct Book {
    name: &'static str,
    forms: Forms,
    pages: Vec<Page>,
}

#[derive(Serialize)]
struct Forms {
    #[serde(skip_serializing_if = "Option::is_none")]
    folder: Option<Folder>,
    zip: Archive,
}

#[derive(Serialize)]
struct Folder {
    path: String,
    tree_sha256: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    omitted: Vec<String>,
}

#[derive(Serialize)]
struct Archive {
    path: String,
    sha256: String,
}

#[derive(Serialize)]
struct Page {
    id: u16,
    entry: String,
    width: u32,
    height: u32,
    sha256: String,
}

struct Member {
    entry: String,
    bytes: Vec<u8>,
}

struct BookFiles {
    name: &'static str,
    members: Vec<Member>,
    pages: Vec<Page>,
    zip_only: bool,
}

/// Read the exact Git revision to record in the generated manifest.
pub(crate) fn revision(root: &Path) -> Result<String, Error> {
    let result = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()
        .map_err(at(root))?;
    if !result.status.success() {
        return Err(Error::Revision(root.to_owned()));
    }
    Ok(String::from_utf8_lossy(&result.stdout).trim().to_owned())
}

/// Create all fixture books and the manifest in a new output directory.
///
/// `generator_revision` identifies the source used to generate the books.
///
/// # Errors
///
/// Returns an error on an existing output directory or a failed encode or write.
pub fn generate(dest: &Path, generator_revision: &str) -> Result<(), Error> {
    fs::create_dir_all(dest.parent().unwrap_or_else(|| Path::new("."))).map_err(at(dest))?;
    fs::create_dir(dest).map_err(at(dest))?;
    let manifest = Manifest {
        schema: MANIFEST_SCHEMA,
        generator: format!("xtask oracle-fixtures {generator_revision}"),
        books: corpus()?
            .into_iter()
            .map(|book| book.write(dest))
            .collect::<Result<_, _>>()?,
    };
    let path = dest.join("manifest.json");
    let mut json = serde_json::to_vec_pretty(&manifest)?;
    json.push(b'\n');
    fs::write(&path, json).map_err(at(&path))
}

fn corpus() -> Result<Vec<BookFiles>, Error> {
    let mut books = vec![
        numbered_book("even-10", 10, PORTRAIT, &[])?,
        numbered_book("odd-9", 9, PORTRAIT, &[])?,
        numbered_book("wide-insert-12", 12, PORTRAIT, &[5, 8])?,
        numbered_book("wide-first-last-6", 6, PORTRAIT, &[1, 6])?,
        numbered_book("landscape-4", 4, SHORT, &[])?,
        named_book(
            "jp-names-8",
            &[
                "表紙.png",
                "第１話.png",
                "第２話.png",
                "第10話.png",
                "第2話.png",
                "あとがき.png",
                "ｶﾊﾞｰ.png",
                "目次.png",
            ],
        )?,
        named_book("sort-corpus-16", SORT_NAMES)?,
        named_book(
            "dup-names-4",
            &["001.png", "001.png", "sub/001.png", "002.png"],
        )?,
    ];
    books.last_mut().unwrap().zip_only = true;

    let mut junk = numbered_book("macosx-junk-5", 3, PORTRAIT, &[])?;
    junk.zip_only = true;
    junk.add_member("__MACOSX/._001.png", b"synthetic AppleDouble junk".to_vec());
    junk.add_page("__MACOSX/001.png".to_owned(), 4, PORTRAIT)?;
    junk.add_member(".DS_Store", b"synthetic Finder junk".to_vec());
    books.push(junk);

    let mut nested = BookFiles::new("nested-2x3");
    for (dir, ids) in [("a", 1..=3), ("b", 4..=6)] {
        let mut inner = BookFiles::new("book");
        for (index, id) in (1..=3).zip(ids) {
            inner.add_page(format!("{index:03}.png"), id, PORTRAIT)?;
        }
        let archive = format!("{dir}/book.zip");
        nested.add_member(&archive, inner.zip().map_err(at(Path::new(&archive)))?);
        nested
            .pages
            .extend(inner.pages.into_iter().map(|page| Page {
                entry: format!("{archive}/{}", page.entry),
                ..page
            }));
    }
    books.push(nested);

    let mut subfolders = BookFiles::new("subfolders-9");
    for chapter in 1..=3 {
        for index in 1..=3 {
            subfolders.add_page(
                format!("ch{chapter}/{index:03}.png"),
                (chapter - 1) * 3 + index,
                PORTRAIT,
            )?;
        }
    }
    books.push(subfolders);
    Ok(books)
}

fn numbered_book(
    name: &'static str,
    count: u16,
    size: (u32, u32),
    wide_ids: &[u16],
) -> Result<BookFiles, Error> {
    let mut book = BookFiles::new(name);
    for id in 1..=count {
        let size = if wide_ids.contains(&id) { WIDE } else { size };
        book.add_page(format!("{id:03}.png"), id, size)?;
    }
    Ok(book)
}

fn named_book(name: &'static str, entries: &[&str]) -> Result<BookFiles, Error> {
    let mut book = BookFiles::new(name);
    for (id, entry) in (1..).zip(entries) {
        book.add_page((*entry).to_owned(), id, PORTRAIT)?;
    }
    Ok(book)
}

impl BookFiles {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            members: Vec::new(),
            pages: Vec::new(),
            zip_only: false,
        }
    }

    fn add_member(&mut self, entry: &str, bytes: Vec<u8>) {
        self.members.push(Member {
            entry: entry.to_owned(),
            bytes,
        });
    }

    fn add_page(
        &mut self,
        entry: String,
        id: u16,
        (width, height): (u32, u32),
    ) -> Result<(), Error> {
        let mut bytes = Vec::new();
        let image = page_image(id, width, height);
        PngEncoder::new_with_quality(&mut bytes, CompressionType::Fast, FilterType::NoFilter)
            .write_image(image.as_raw(), width, height, ExtendedColorType::Rgb8)?;
        self.pages.push(Page {
            id,
            entry: entry.clone(),
            width,
            height,
            sha256: sha256(&bytes),
        });
        self.members.push(Member { entry, bytes });
        Ok(())
    }

    fn zip(&self) -> io::Result<Vec<u8>> {
        let mut zip = ZipBuilder::new(Cursor::new(Vec::new()));
        for member in &self.members {
            let spec = MemberSpec {
                utf8_flag: true,
                // DOS date for 2020-01-01, midnight.
                dos_datetime: ((2020 - 1980) << 9 | 1 << 5 | 1) << 16,
                ..MemberSpec::stored(member.entry.as_bytes())
            };
            zip.add(spec, &member.bytes)?;
        }
        Ok(zip.finish(&[], Zip64::Auto)?.into_inner())
    }

    fn write(self, dest: &Path) -> Result<Book, Error> {
        let zip = format!("zip/{}.zip", self.name);
        let path = dest.join(&zip);
        let bytes = self.zip().map_err(at(&path))?;
        write_file(&path, &bytes)?;
        let folder = if self.zip_only {
            None
        } else {
            Some(self.write_folder(dest)?)
        };
        Ok(Book {
            name: self.name,
            forms: Forms {
                folder,
                zip: Archive {
                    path: zip,
                    sha256: sha256(&bytes),
                },
            },
            pages: self.pages,
        })
    }

    fn write_folder(&self, dest: &Path) -> Result<Folder, Error> {
        let path = format!("folder/{}", self.name);
        let dir = dest.join(&path);
        let mut entries = Vec::new();
        let mut omitted = Vec::new();
        for member in &self.members {
            let file = dir.join(&member.entry);
            // a1.png precedes A1.png in the sort corpus. The archive keeps both spellings.
            if member.entry == "A1.png" && file.try_exists().map_err(at(&file))? {
                omitted.push(member.entry.clone());
                continue;
            }
            write_file(&file, &member.bytes)?;
            entries.push(format!("{}\0{}\n", member.entry, sha256(&member.bytes)));
        }
        entries.sort_unstable();
        Ok(Folder {
            path,
            tree_sha256: sha256(entries.concat().as_bytes()),
            omitted,
        })
    }
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    fs::create_dir_all(path.parent().unwrap()).map_err(at(path))?;
    fs::write(path, bytes).map_err(at(path))
}

pub(crate) fn page_image(id: u16, width: u32, height: u32) -> RgbImage {
    let half = width / 2;
    let cell = half / 16;
    let y = (height - cell) / 2;
    let mut img = RgbImage::new(width, height);
    let mut row = vec![0; (width * 3) as usize];
    for pixel in row[12..(half * 3) as usize].as_chunks_mut::<3>().0 {
        pixel.copy_from_slice(&LEFT.0);
    }
    for pixel in row[(half * 3) as usize..(width * 3 - 12) as usize]
        .as_chunks_mut::<3>()
        .0
    {
        pixel.copy_from_slice(&RIGHT.0);
    }
    for line in img
        .as_mut()
        .chunks_exact_mut(row.len())
        .skip(4)
        .take(height as usize - 8)
    {
        line.copy_from_slice(&row);
    }
    for (offset, bit, side) in [(0, WHITE, 'L'), (half, BLACK, 'R')] {
        let x = offset + 3 * cell / 2;
        square(&mut img, x, y - cell, cell, GREEN);
        square(&mut img, x, y, cell, RED);
        square(&mut img, x + cell, y, cell, bit);
        for i in 0..10 {
            let bit = if id & (1 << (9 - i)) == 0 {
                WHITE
            } else {
                BLACK
            };
            square(&mut img, x + (2 + i) * cell, y, cell, bit);
        }
        square(&mut img, x + 12 * cell, y, cell, BLUE);
        label(&mut img, offset, y + cell * 2, cell, &format!("{id}{side}"));
    }
    img
}

fn square(img: &mut RgbImage, x: u32, y: u32, size: u32, color: Rgb<u8>) {
    for dy in 0..size {
        for dx in 0..size {
            img.put_pixel(x + dx, y + dy, color);
        }
    }
}

fn label(img: &mut RgbImage, offset: u32, y: u32, cell: u32, text: &str) {
    const DIGITS: [[u8; 5]; 10] = [
        [7, 5, 5, 5, 7],
        [2, 6, 2, 2, 7],
        [7, 1, 7, 4, 7],
        [7, 1, 3, 1, 7],
        [5, 5, 7, 1, 1],
        [7, 4, 7, 1, 7],
        [7, 4, 7, 5, 7],
        [7, 1, 1, 1, 1],
        [7, 5, 7, 5, 7],
        [7, 5, 7, 1, 7],
    ];
    let size = cell / 2;
    let width = (4 * u32::try_from(text.len()).unwrap() - 1) * size;
    let mut x = offset + (img.width() / 2 - width) / 2;
    for letter in text.bytes() {
        let glyph = match letter {
            b'L' => [4, 4, 4, 4, 7],
            b'R' => [6, 5, 6, 5, 5],
            digit => DIGITS[usize::from(digit - b'0')],
        };
        for (row, bits) in (0..).zip(glyph) {
            for col in 0..3 {
                if bits & (4 >> col) != 0 {
                    square(img, x + col * size, y + row * size, size, BLACK);
                }
            }
        }
        x += 4 * size;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_corpus_records_every_book_and_exact_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let dest = tmp.path().join("fixtures");
        let args = ["oracle-fixtures".to_owned(), dest.display().to_string()];
        let mut report = Vec::new();
        crate::run(&args, root, &mut report).unwrap();
        assert!(String::from_utf8(report).unwrap().contains("manifest.json"));
        assert!(crate::run(&args, root, &mut Vec::new()).is_err());

        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(dest.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["schema"], MANIFEST_SCHEMA);
        assert_eq!(
            manifest["generator"],
            format!("xtask oracle-fixtures {}", revision(root).unwrap())
        );
        let books = manifest["books"].as_array().unwrap();
        assert_eq!(books.len(), 11);
        for book in books {
            let zip = &book["forms"]["zip"];
            let bytes = fs::read(dest.join(zip["path"].as_str().unwrap())).unwrap();
            assert_eq!(zip["sha256"], sha256(&bytes));
        }
        let wide = &books[2];
        let folder = &wide["forms"]["folder"];
        let dir = dest.join(folder["path"].as_str().unwrap());
        let pages = wide["pages"].as_array().unwrap();
        assert_eq!(pages.len(), 12);
        let mut lines = Vec::new();
        for page in pages {
            let entry = page["entry"].as_str().unwrap();
            let bytes = fs::read(dir.join(entry)).unwrap();
            let hash = sha256(&bytes);
            assert_eq!(page["sha256"], hash);
            lines.push(format!("{entry}\0{hash}\n"));
        }
        assert_eq!(folder["tree_sha256"], sha256(lines.concat().as_bytes()));
        for (index, page) in pages.iter().enumerate() {
            assert_eq!(page["id"], index + 1);
            assert_eq!(page["height"], 1200);
            assert_eq!(
                page["width"],
                if [4, 7].contains(&index) { 1600 } else { 800 }
            );
        }
        let dup = &books[7];
        assert!(dup["forms"].get("folder").is_none());
        assert_eq!(dup["pages"][0]["entry"], dup["pages"][1]["entry"]);
        assert_ne!(dup["pages"][0]["sha256"], dup["pages"][1]["sha256"]);
    }
}
