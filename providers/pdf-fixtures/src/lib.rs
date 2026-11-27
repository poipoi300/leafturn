//! Deterministic PDFs for the PDF provider's tests, generated in code so
//! nothing binary is checked in.
//!
//! [`document`] writes a well-formed file with a correct cross-reference
//! table: pages of chosen sizes and rotations, each painted with a colour
//! that [`page_colour`] predicts and a red rectangle at a known place, plus
//! an optional outline. The [`hostile`] module damages or abuses that shape.

use std::fmt::Write as _;

pub mod hostile;

/// One page to generate.
#[derive(Clone, Debug, PartialEq)]
pub struct PageSpec {
    /// `MediaBox` width in points.
    pub width: f64,
    /// `MediaBox` height in points.
    pub height: f64,
    /// `/Rotate`, a multiple of 90.
    pub rotate: i32,
}

impl PageSpec {
    /// An unrotated page.
    #[must_use]
    pub const fn new(width: f64, height: f64) -> Self {
        Self {
            width,
            height,
            rotate: 0,
        }
    }

    /// The same page turned by `rotate` degrees.
    #[must_use]
    pub const fn rotated(mut self, rotate: i32) -> Self {
        self.rotate = rotate;
        self
    }
}

/// One bookmark to generate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineSpec {
    /// The label.
    pub title: String,
    /// The page it opens (zero-based), or none for a bookmark without a destination.
    pub page: Option<usize>,
    /// Nested bookmarks.
    pub children: Vec<OutlineSpec>,
}

impl OutlineSpec {
    /// A leaf bookmark.
    #[must_use]
    pub fn leaf(title: &str, page: Option<usize>) -> Self {
        Self {
            title: title.into(),
            page,
            children: Vec::new(),
        }
    }

    /// A bookmark with children.
    #[must_use]
    pub fn parent(title: &str, page: Option<usize>, children: Vec<Self>) -> Self {
        Self {
            title: title.into(),
            page,
            children,
        }
    }
}

/// The opaque background colour of page `index`, as RGB bytes.
#[must_use]
pub const fn page_colour(index: usize) -> [u8; 3] {
    // Reduced modulo 6 first, so the cast cannot truncate.
    #[expect(clippy::cast_possible_truncation, reason = "index % 6 is below 6")]
    let step = (index % 6) as u8;
    [200 + step * 8, 230 - step * 10, 120 + step * 15]
}

/// Where the red rectangle lies, as fractions of the page's width and
/// height from its top-left corner: `(left, top, width, height)`, for the
/// page as displayed (before `/Rotate`, the rectangle is turned with it).
pub const RED_BOX: (f64, f64, f64, f64) = (0.1, 0.7, 0.3, 0.2);

/// A byte-level writer for numbered objects and a trailer.
#[derive(Default)]
pub struct Writer {
    out: Vec<u8>,
    offsets: Vec<usize>,
}

impl Writer {
    /// Starts a file with the header and a binary-marker comment.
    #[must_use]
    pub fn new() -> Self {
        Self {
            out: b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n".to_vec(),
            offsets: Vec::new(),
        }
    }

    /// The number the next object receives.
    #[must_use]
    pub fn next_number(&self) -> usize {
        self.offsets.len() + 1
    }

    /// Writes `body` as the next object and returns its number.
    pub fn object(&mut self, body: &[u8]) -> usize {
        let number = self.next_number();
        self.offsets.push(self.out.len());
        self.out
            .extend_from_slice(format!("{number} 0 obj\n").as_bytes());
        self.out.extend_from_slice(body);
        self.out.extend_from_slice(b"\nendobj\n");
        number
    }

    /// Writes a stream object with the given dictionary entries.
    pub fn stream(&mut self, entries: &str, data: &[u8]) -> usize {
        let mut body = format!("<< {entries} /Length {} >>\nstream\n", data.len()).into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        self.object(&body)
    }

    /// Reserves the next object number so a later object can refer to it.
    pub fn reserve(&mut self) -> usize {
        let number = self.next_number();
        self.offsets.push(usize::MAX);
        number
    }

    /// Fills a number returned by [`Self::reserve`].
    pub fn fill(&mut self, number: usize, body: &[u8]) {
        self.offsets[number - 1] = self.out.len();
        self.out
            .extend_from_slice(format!("{number} 0 obj\n").as_bytes());
        self.out.extend_from_slice(body);
        self.out.extend_from_slice(b"\nendobj\n");
    }

    /// Writes the cross-reference table and trailer with `trailer` entries.
    #[must_use]
    pub fn finish(mut self, trailer: &str) -> Vec<u8> {
        let start = self.out.len();
        let count = self.offsets.len() + 1;
        let mut table = format!("xref\n0 {count}\n0000000000 65535 f \n");
        for offset in &self.offsets {
            writeln!(table, "{offset:010} 00000 n ").expect("string writes succeed");
        }
        write!(
            table,
            "trailer\n<< /Size {count} {trailer} >>\nstartxref\n{start}\n%%EOF\n"
        )
        .expect("string writes succeed");
        self.out.extend_from_slice(table.as_bytes());
        self.out
    }
}

/// The page content: background, a red box and a line of text.
#[must_use]
pub fn page_content(index: usize, width: f64, height: f64) -> String {
    let [red, green, blue] = page_colour(index);
    let (left, top, box_width, box_height) = RED_BOX;
    format!(
        "q {:.3} {:.3} {:.3} rg 0 0 {width} {height} re f Q\n\
         q 1 0 0 rg {:.2} {:.2} {:.2} {:.2} re f Q\n\
         BT /F1 24 Tf 0 0 0 rg {:.2} {:.2} Td (Page {}) Tj ET\n",
        f64::from(red) / 255.0,
        f64::from(green) / 255.0,
        f64::from(blue) / 255.0,
        left * width,
        (1.0 - top - box_height) * height,
        box_width * width,
        box_height * height,
        0.1 * width,
        0.9 * height,
        index + 1,
    )
}

fn escape(text: &str) -> String {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let mut out = String::from("<FEFF");
    for unit in utf16 {
        write!(out, "{unit:04X}").expect("string writes succeed");
    }
    out.push('>');
    out
}

fn destination(pages: &[usize], page: Option<usize>) -> String {
    page.and_then(|page| pages.get(page))
        .map_or_else(String::new, |object| format!("/Dest [{object} 0 R /Fit] "))
}

fn write_outline(
    writer: &mut Writer,
    pages: &[usize],
    parent: usize,
    items: &[OutlineSpec],
) -> Option<(usize, usize)> {
    let numbers: Vec<usize> = items.iter().map(|_| writer.reserve()).collect();
    for (position, item) in items.iter().enumerate() {
        let children = write_outline(writer, pages, numbers[position], &item.children);
        let mut body = format!(
            "<< /Title {} /Parent {parent} 0 R {}",
            escape(&item.title),
            destination(pages, item.page)
        );
        if position > 0 {
            write!(body, "/Prev {} 0 R ", numbers[position - 1]).expect("string writes succeed");
        }
        if let Some(next) = numbers.get(position + 1) {
            write!(body, "/Next {next} 0 R ").expect("string writes succeed");
        }
        if let Some((first, last)) = children {
            write!(
                body,
                "/First {first} 0 R /Last {last} 0 R /Count {} ",
                item.children.len()
            )
            .expect("string writes succeed");
        }
        body.push_str(">>");
        writer.fill(numbers[position], body.as_bytes());
    }
    Some((*numbers.first()?, *numbers.last()?))
}

/// A well-formed document with the given pages and outline.
#[must_use]
pub fn document(pages: &[PageSpec], outline: &[OutlineSpec]) -> Vec<u8> {
    let mut writer = Writer::new();
    let catalog = writer.reserve();
    let tree = writer.reserve();
    let font = writer.object(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let mut page_numbers = Vec::new();
    for (index, spec) in pages.iter().enumerate() {
        let content = writer.stream("", page_content(index, spec.width, spec.height).as_bytes());
        let page = writer.object(
            format!(
                "<< /Type /Page /Parent {tree} 0 R /MediaBox [0 0 {} {}] /Rotate {} \
                 /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>",
                spec.width, spec.height, spec.rotate
            )
            .as_bytes(),
        );
        page_numbers.push(page);
    }
    let kids: String = page_numbers.iter().map(|n| format!("{n} 0 R ")).collect();
    writer.fill(
        tree,
        format!(
            "<< /Type /Pages /Kids [{kids}] /Count {} >>",
            page_numbers.len()
        )
        .as_bytes(),
    );
    let outlines = if outline.is_empty() {
        String::new()
    } else {
        let root = writer.reserve();
        let (first, last) = write_outline(&mut writer, &page_numbers, root, outline)
            .expect("a non-empty outline has ends");
        writer.fill(
            root,
            format!(
                "<< /Type /Outlines /First {first} 0 R /Last {last} 0 R /Count {} >>",
                outline.len()
            )
            .as_bytes(),
        );
        format!("/Outlines {root} 0 R ")
    };
    writer.fill(
        catalog,
        format!("<< /Type /Catalog /Pages {tree} 0 R {outlines}>>").as_bytes(),
    );
    writer.finish(&format!("/Root {catalog} 0 R"))
}

/// `count` identical A4-ish pages with no outline.
#[must_use]
pub fn plain(count: usize) -> Vec<u8> {
    document(&vec![PageSpec::new(300.0, 400.0); count], &[])
}

/// A mixed-size, mixed-rotation, three-page document with a nested outline:
/// a small portrait page, a landscape page, and a page turned a quarter.
#[must_use]
pub fn sample() -> Vec<u8> {
    document(
        &[
            PageSpec::new(300.0, 400.0),
            PageSpec::new(800.0, 500.0),
            PageSpec::new(200.0, 300.0).rotated(90),
        ],
        &[
            OutlineSpec::parent(
                "Part one",
                Some(0),
                vec![
                    OutlineSpec::leaf("Chapter 1 · 章", Some(0)),
                    OutlineSpec::leaf("Chapter 2", Some(1)),
                ],
            ),
            OutlineSpec::leaf("Part two", Some(2)),
            OutlineSpec::leaf("Nowhere", None),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_deterministic_and_small() {
        assert_eq!(sample(), sample());
        assert!(sample().len() < 8 << 10);
        assert!(sample().starts_with(b"%PDF-1.7\n"));
        assert!(sample().ends_with(b"%%EOF\n"));
    }

    #[test]
    fn xref_offsets_point_at_their_objects() {
        let bytes = plain(2);
        let text = String::from_utf8_lossy(&bytes);
        let table = text.split("xref\n").nth(1).unwrap();
        let entries: Vec<&str> = table
            .lines()
            .skip(2)
            .take_while(|line| line.ends_with(" n "))
            .collect();
        assert!(entries.len() > 4);
        for (position, entry) in entries.iter().enumerate() {
            let number = position + 1;
            let offset: usize = entry[..10].parse().unwrap();
            assert!(
                bytes[offset..].starts_with(format!("{number} 0 obj").as_bytes()),
                "object {number}"
            );
        }
    }

    #[test]
    fn page_colours_differ_between_neighbours() {
        assert_ne!(page_colour(0), page_colour(1));
        assert_eq!(page_colour(0), page_colour(6));
    }

    #[test]
    fn titles_are_written_as_utf16() {
        assert_eq!(escape("A章"), "<FEFF00417AE0>");
    }
}
