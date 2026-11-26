//! Damaged and abusive PDFs. Each is small; none needs more than a few
//! kilobytes, because the abuse is in what the file claims.

use crate::{PageSpec, Writer, document, page_content, plain, sample};

/// Bytes that are no PDF at all.
#[must_use]
pub fn not_a_pdf() -> Vec<u8> {
    b"PK\x03\x04 this is not a PDF".to_vec()
}

/// A valid file cut off after `keep` bytes, which loses the trailer.
#[must_use]
pub fn truncated(keep: usize) -> Vec<u8> {
    let mut bytes = sample();
    bytes.truncate(keep.min(bytes.len()));
    bytes
}

/// A valid file whose cross-reference offsets are all wrong.
#[must_use]
pub fn bad_xref() -> Vec<u8> {
    let bytes = sample();
    let text = String::from_utf8_lossy(&bytes).replace("00000 n", "99999 n");
    text.into_bytes()
}

/// A single page whose media box is `box_entries`, written verbatim.
#[must_use]
pub fn with_media_box(box_entries: &str) -> Vec<u8> {
    let mut writer = Writer::new();
    let catalog = writer.reserve();
    let tree = writer.reserve();
    let content = writer.stream("", page_content(0, 100.0, 100.0).as_bytes());
    let font = writer.object(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let page = writer.object(
        format!(
            "<< /Type /Page /Parent {tree} 0 R /MediaBox [{box_entries}] \
             /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>"
        )
        .as_bytes(),
    );
    writer.fill(
        tree,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>").as_bytes(),
    );
    writer.fill(
        catalog,
        format!("<< /Type /Catalog /Pages {tree} 0 R >>").as_bytes(),
    );
    writer.finish(&format!("/Root {catalog} 0 R"))
}

/// A media box a billion points on a side.
#[must_use]
pub fn huge_media_box() -> Vec<u8> {
    with_media_box("0 0 1000000000 1000000000")
}

/// A media box with no area.
#[must_use]
pub fn zero_media_box() -> Vec<u8> {
    with_media_box("0 0 0 0")
}

/// A media box with infinite-looking and malformed numbers.
#[must_use]
pub fn nonsense_media_box() -> Vec<u8> {
    with_media_box("nan inf -1e999 99999999999999999999999")
}

/// A page tree that claims four billion pages and holds one.
#[must_use]
pub fn page_count_lie() -> Vec<u8> {
    let text = String::from_utf8_lossy(&plain(1)).replace("/Count 1", "/Count 4000000000");
    text.into_bytes()
}

/// `count` pages sharing one content stream: a long page list in few bytes.
#[must_use]
pub fn many_pages(count: usize) -> Vec<u8> {
    let mut writer = Writer::new();
    let catalog = writer.reserve();
    let tree = writer.reserve();
    let content = writer.stream("", page_content(0, 100.0, 100.0).as_bytes());
    let font = writer.object(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let mut kids = String::new();
    for _ in 0..count {
        let page = writer.object(
            format!(
                "<< /Type /Page /Parent {tree} 0 R /MediaBox [0 0 100 100] \
                 /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>"
            )
            .as_bytes(),
        );
        kids.push_str(&format!("{page} 0 R "));
    }
    writer.fill(
        tree,
        format!("<< /Type /Pages /Kids [{kids}] /Count {count} >>").as_bytes(),
    );
    writer.fill(
        catalog,
        format!("<< /Type /Catalog /Pages {tree} 0 R >>").as_bytes(),
    );
    writer.finish(&format!("/Root {catalog} 0 R"))
}

/// A page tree `depth` levels deep, one page at the bottom.
#[must_use]
pub fn deep_page_tree(depth: usize) -> Vec<u8> {
    let mut writer = Writer::new();
    let catalog = writer.reserve();
    let font = writer.object(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let content = writer.stream("", page_content(0, 100.0, 100.0).as_bytes());
    let nodes: Vec<usize> = (0..depth).map(|_| writer.reserve()).collect();
    let page = writer.object(
        format!(
            "<< /Type /Page /Parent {} 0 R /MediaBox [0 0 100 100] \
             /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>",
            nodes[depth - 1]
        )
        .as_bytes(),
    );
    for (position, node) in nodes.iter().enumerate() {
        let child = nodes.get(position + 1).copied().unwrap_or(page);
        let parent = if position == 0 {
            String::new()
        } else {
            format!("/Parent {} 0 R ", nodes[position - 1])
        };
        writer.fill(
            *node,
            format!("<< /Type /Pages {parent}/Kids [{child} 0 R] /Count 1 >>").as_bytes(),
        );
    }
    writer.fill(
        catalog,
        format!("<< /Type /Catalog /Pages {} 0 R >>", nodes[0]).as_bytes(),
    );
    writer.finish(&format!("/Root {catalog} 0 R"))
}

/// A page tree that contains itself.
#[must_use]
pub fn page_tree_cycle() -> Vec<u8> {
    let mut writer = Writer::new();
    let catalog = writer.reserve();
    let tree = writer.reserve();
    let content = writer.stream("", page_content(0, 100.0, 100.0).as_bytes());
    let font = writer.object(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let page = writer.object(
        format!(
            "<< /Type /Page /Parent {tree} 0 R /MediaBox [0 0 100 100] \
             /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>"
        )
        .as_bytes(),
    );
    writer.fill(
        tree,
        format!("<< /Type /Pages /Kids [{tree} 0 R {page} 0 R] /Count 2 >>").as_bytes(),
    );
    writer.fill(
        catalog,
        format!("<< /Type /Catalog /Pages {tree} 0 R >>").as_bytes(),
    );
    writer.finish(&format!("/Root {catalog} 0 R"))
}

/// An outline whose items loop through `/Next` and `/First`, with `count`
/// bookmarks that all point back at the first.
#[must_use]
pub fn outline_cycle(count: usize) -> Vec<u8> {
    let mut writer = Writer::new();
    let catalog = writer.reserve();
    let tree = writer.reserve();
    let root = writer.reserve();
    let content = writer.stream("", page_content(0, 100.0, 100.0).as_bytes());
    let font = writer.object(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let page = writer.object(
        format!(
            "<< /Type /Page /Parent {tree} 0 R /MediaBox [0 0 100 100] \
             /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>"
        )
        .as_bytes(),
    );
    let items: Vec<usize> = (0..count).map(|_| writer.reserve()).collect();
    for (position, item) in items.iter().enumerate() {
        let next = items[(position + 1) % count];
        writer.fill(
            *item,
            format!(
                "<< /Title (Loop {position}) /Parent {root} 0 R /Dest [{page} 0 R /Fit] \
                 /Next {next} 0 R /First {} 0 R /Last {} 0 R /Count 1 >>",
                items[0], items[0]
            )
            .as_bytes(),
        );
    }
    writer.fill(
        tree,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>").as_bytes(),
    );
    writer.fill(
        root,
        format!(
            "<< /Type /Outlines /First {} 0 R /Last {} 0 R /Count {count} >>",
            items[0],
            items[count - 1]
        )
        .as_bytes(),
    );
    writer.fill(
        catalog,
        format!("<< /Type /Catalog /Pages {tree} 0 R /Outlines {root} 0 R >>").as_bytes(),
    );
    writer.finish(&format!("/Root {catalog} 0 R"))
}

/// An outline `depth` levels deep, each level one bookmark.
#[must_use]
pub fn outline_deep(depth: usize) -> Vec<u8> {
    let mut spec = crate::OutlineSpec::leaf("bottom", Some(0));
    for level in (0..depth).rev() {
        spec = crate::OutlineSpec::parent(&format!("level {level}"), Some(0), vec![spec]);
    }
    document(&[PageSpec::new(100.0, 100.0)], &[spec])
}

/// An outline with `count` top-level bookmarks.
#[must_use]
pub fn outline_wide(count: usize) -> Vec<u8> {
    let items: Vec<_> = (0..count)
        .map(|n| crate::OutlineSpec::leaf(&format!("item {n}"), Some(0)))
        .collect();
    document(&[PageSpec::new(100.0, 100.0)], &items)
}

/// A file that declares encryption it cannot satisfy, so it needs a password.
#[must_use]
pub fn encrypted() -> Vec<u8> {
    let mut writer = Writer::new();
    let catalog = writer.reserve();
    let tree = writer.reserve();
    let zero = format!("<{}>", "00".repeat(32));
    let encrypt = writer
        .object(format!("<< /Filter /Standard /V 1 /R 2 /P -44 /O {zero} /U {zero} >>").as_bytes());
    let content = writer.stream("", b"0 0 10 10 re f");
    let page = writer.object(
        format!(
            "<< /Type /Page /Parent {tree} 0 R /MediaBox [0 0 100 100] /Contents {content} 0 R >>"
        )
        .as_bytes(),
    );
    writer.fill(
        tree,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>").as_bytes(),
    );
    writer.fill(
        catalog,
        format!("<< /Type /Catalog /Pages {tree} 0 R >>").as_bytes(),
    );
    writer.finish(&format!(
        "/Root {catalog} 0 R /Encrypt {encrypt} 0 R /ID [<{id}> <{id}>]",
        id = "11".repeat(16)
    ))
}

/// A page that paints a form XObject which paints itself.
#[must_use]
pub fn recursive_form() -> Vec<u8> {
    let mut writer = Writer::new();
    let catalog = writer.reserve();
    let tree = writer.reserve();
    let form = writer.reserve();
    writer.fill(
        form,
        format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] \
             /Resources << /XObject << /Fm {form} 0 R >> >> /Length 28 >>\nstream\n\
             0 1 0 rg 0 0 50 50 re f /Fm Do\nendstream"
        )
        .as_bytes(),
    );
    let content = writer.stream("", b"/Fm Do");
    let page = writer.object(
        format!(
            "<< /Type /Page /Parent {tree} 0 R /MediaBox [0 0 100 100] \
             /Resources << /XObject << /Fm {form} 0 R >> >> /Contents {content} 0 R >>"
        )
        .as_bytes(),
    );
    writer.fill(
        tree,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>").as_bytes(),
    );
    writer.fill(
        catalog,
        format!("<< /Type /Catalog /Pages {tree} 0 R >>").as_bytes(),
    );
    writer.finish(&format!("/Root {catalog} 0 R"))
}

/// A page that draws an image claiming `side` × `side` pixels from a few bytes.
#[must_use]
pub fn image_bomb(side: u32) -> Vec<u8> {
    let mut writer = Writer::new();
    let catalog = writer.reserve();
    let tree = writer.reserve();
    let image = writer.stream(
        &format!(
            "/Type /XObject /Subtype /Image /Width {side} /Height {side} \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode"
        ),
        &[0x78, 0x9c, 0x63, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01],
    );
    let content = writer.stream("", b"q 100 0 0 100 0 0 cm /Im Do Q");
    let page = writer.object(
        format!(
            "<< /Type /Page /Parent {tree} 0 R /MediaBox [0 0 100 100] \
             /Resources << /XObject << /Im {image} 0 R >> >> /Contents {content} 0 R >>"
        )
        .as_bytes(),
    );
    writer.fill(
        tree,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>").as_bytes(),
    );
    writer.fill(
        catalog,
        format!("<< /Type /Catalog /Pages {tree} 0 R >>").as_bytes(),
    );
    writer.finish(&format!("/Root {catalog} 0 R"))
}

/// A one-page document whose page draws `content` with `resources`, after
/// `parts` has added the objects they name, numbered from 3.
fn page_using(
    resources: &str,
    content: &[u8],
    parts: impl FnOnce(&mut Writer) -> usize,
) -> Vec<u8> {
    let mut writer = Writer::new();
    let catalog = writer.reserve();
    let tree = writer.reserve();
    let part = parts(&mut writer);
    let content = writer.stream("", content);
    let page = writer.object(
        format!(
            "<< /Type /Page /Parent {tree} 0 R /MediaBox [0 0 100 100] \
             /Resources << {} >> /Contents {content} 0 R >>",
            resources.replace("PART", &part.to_string())
        )
        .as_bytes(),
    );
    writer.fill(
        tree,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>").as_bytes(),
    );
    writer.fill(
        catalog,
        format!("<< /Type /Catalog /Pages {tree} 0 R >>").as_bytes(),
    );
    writer.finish(&format!("/Root {catalog} 0 R"))
}

/// A fax-coded image whose row length asks for a terabyte, from 1 KB of data.
#[must_use]
pub fn ccitt_bomb() -> Vec<u8> {
    page_using(
        "/XObject << /Im PART 0 R >>",
        b"q 100 0 0 100 0 0 cm /Im Do Q",
        |writer| {
            writer.stream(
                "/Type /XObject /Subtype /Image /Width 1000000 /Height 1000000 \
                 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /CCITTFaxDecode \
                 /DecodeParms << /K -1 /Columns 1000000 /Rows 1000000 >>",
                &[0x5a; 1000],
            )
        },
    )
}

/// A shading whose PostScript calculator function nests `depth` braces deep.
#[must_use]
pub fn deep_function(depth: usize) -> Vec<u8> {
    let mut program = vec![b'{'; depth];
    program.extend(vec![b'}'; depth]);
    page_using("/Shading << /Sh PART 0 R >>", b"/Sh sh", |writer| {
        let function = writer.stream(
            "/FunctionType 4 /Domain [0 1] /Range [0 1 0 1 0 1]",
            &program,
        );
        writer.object(
            format!(
                "<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 100 0] \
                 /Function {function} 0 R /Extend [true true] >>"
            )
            .as_bytes(),
        )
    })
}

/// An LSB-first bit writer, as deflate packs its output.
#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    accumulator: u32,
    held: u32,
}

impl Bits {
    /// `count` bits of `value`, least significant first.
    fn value(&mut self, value: u32, count: u32) {
        self.accumulator |= value << self.held;
        self.held += count;
        while self.held >= 8 {
            self.out.push(self.accumulator.to_le_bytes()[0]);
            self.accumulator >>= 8;
            self.held -= 8;
        }
    }

    /// A Huffman code, which deflate writes most significant bit first.
    fn code(&mut self, code: u32, length: u32) {
        for bit in (0..length).rev() {
            self.value((code >> bit) & 1, 1);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.held > 0 {
            self.out.push(self.accumulator.to_le_bytes()[0]);
        }
        self.out
    }
}

/// A zlib stream of `length` zero bytes in about `length / 1032` bytes: one
/// dynamic-Huffman block of a literal, then 258-byte copies at distance one.
fn zeros_zlib(length: u64) -> Vec<u8> {
    let mut bits = Bits::default();
    // Final block, dynamic Huffman; 286 literal/length and 1 distance codes
    // are declared, and 18 code-length codes.
    bits.value(1, 1);
    bits.value(2, 2);
    bits.value(29, 5);
    bits.value(0, 5);
    bits.value(14, 4);
    // Code-length codes in deflate's order; only 18, 2 and 1 are in use.
    let lengths = [0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 2];
    for length in lengths {
        bits.value(length, 3);
    }
    // Their codes: symbol 18 is `0`, symbol 1 is `10`, symbol 2 is `11`.
    let (zero_run, one, two) = ((0, 1), (0b10, 2), (0b11, 2));
    // Literal/length lengths: symbol 0 is 2, 256 is 2, 285 is 1, the rest 0,
    // then distance symbol 0 with length 1.
    bits.code(two.0, two.1);
    bits.code(zero_run.0, zero_run.1);
    bits.value(138 - 11, 7);
    bits.code(zero_run.0, zero_run.1);
    bits.value(117 - 11, 7);
    bits.code(two.0, two.1);
    bits.code(zero_run.0, zero_run.1);
    bits.value(28 - 11, 7);
    bits.code(one.0, one.1);
    bits.code(one.0, one.1);
    // The data: the codes are 285 → `0`, 0 → `10`, 256 → `11`; distance 0 → `0`.
    let (copy, literal, end) = ((0, 1), (0b10, 2), (0b11, 2));
    bits.code(literal.0, literal.1);
    let rest = length.saturating_sub(1);
    for _ in 0..rest / 258 {
        bits.code(copy.0, copy.1);
        bits.code(0, 1);
    }
    for _ in 0..rest % 258 {
        bits.code(literal.0, literal.1);
    }
    bits.code(end.0, end.1);
    let mut stream = vec![0x78, 0x9c];
    stream.extend(bits.finish());
    // Adler-32 of zeros: the sum stays 1 and the running sum counts bytes.
    let adler = (u32::try_from(length % 65_521).expect("below 65521") << 16) | 1;
    stream.extend(adler.to_be_bytes());
    stream
}

/// A page that draws a `side` × `side` RGB image whose pixels are all zero
/// and compress a thousandfold: a few hundred kilobytes that inflate to
/// `3 * side * side` bytes.
#[must_use]
pub fn inflate_bomb(side: u32) -> Vec<u8> {
    let data = zeros_zlib(u64::from(side) * u64::from(side) * 3);
    let mut writer = Writer::new();
    let catalog = writer.reserve();
    let tree = writer.reserve();
    let image = writer.stream(
        &format!(
            "/Type /XObject /Subtype /Image /Width {side} /Height {side} \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode"
        ),
        &data,
    );
    let content = writer.stream("", b"q 100 0 0 100 0 0 cm /Im Do Q");
    let page = writer.object(
        format!(
            "<< /Type /Page /Parent {tree} 0 R /MediaBox [0 0 100 100] \
             /Resources << /XObject << /Im {image} 0 R >> >> /Contents {content} 0 R >>"
        )
        .as_bytes(),
    );
    writer.fill(
        tree,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>").as_bytes(),
    );
    writer.fill(
        catalog,
        format!("<< /Type /Catalog /Pages {tree} 0 R >>").as_bytes(),
    );
    writer.finish(&format!("/Root {catalog} 0 R"))
}

/// A catalog with JavaScript on open, a launch action and a URI link, none of
/// which a renderer may act on.
#[must_use]
pub fn scripted() -> Vec<u8> {
    let mut writer = Writer::new();
    let catalog = writer.reserve();
    let tree = writer.reserve();
    let content = writer.stream("", page_content(0, 100.0, 100.0).as_bytes());
    let font = writer.object(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let link = writer.object(
        b"<< /Type /Annot /Subtype /Link /Rect [0 0 100 100] /Border [0 0 0] \
          /A << /S /URI /URI (http://127.0.0.1:9/never) >> >>",
    );
    let page = writer.object(
        format!(
            "<< /Type /Page /Parent {tree} 0 R /MediaBox [0 0 100 100] /Annots [{link} 0 R] \
             /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R \
             /AA << /O << /S /JavaScript /JS (app.alert\\(1\\)) >> >> >>"
        )
        .as_bytes(),
    );
    let item = writer.object(b"<< /Title (Launch) /A << /S /Launch /F (/bin/true) >> >>");
    let outlines = writer.object(
        format!("<< /Type /Outlines /First {item} 0 R /Last {item} 0 R /Count 1 >>").as_bytes(),
    );
    writer.fill(
        tree,
        format!("<< /Type /Pages /Kids [{page} 0 R] /Count 1 >>").as_bytes(),
    );
    writer.fill(
        catalog,
        format!(
            "<< /Type /Catalog /Pages {tree} 0 R /Outlines {outlines} 0 R \
             /OpenAction << /S /JavaScript /JS (app.alert\\(2\\)) >> \
             /Names << /JavaScript << /Names [(boot) << /S /JavaScript /JS (this.print\\(\\)) >>] >> >> >>"
        )
        .as_bytes(),
    );
    writer.finish(&format!("/Root {catalog} 0 R"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_hostile_file_is_small() {
        let files = [
            not_a_pdf(),
            truncated(300),
            bad_xref(),
            huge_media_box(),
            zero_media_box(),
            nonsense_media_box(),
            page_count_lie(),
            many_pages(500),
            deep_page_tree(200),
            page_tree_cycle(),
            outline_cycle(4),
            outline_deep(100),
            outline_wide(300),
            encrypted(),
            recursive_form(),
            image_bomb(100_000),
            scripted(),
        ];
        for file in files {
            assert!(file.len() < 256 << 10, "{} bytes", file.len());
        }
    }

    #[test]
    fn the_inflate_bomb_is_small_for_what_it_claims() {
        let bomb = inflate_bomb(4000);
        assert!(bomb.len() < 100 << 10, "{} bytes", bomb.len());
        assert!(bomb.len() * 1000 < 4000 * 4000 * 3);
    }

    #[test]
    fn the_zero_stream_inflates_to_exactly_that_many_zeros() {
        use std::io::Read as _;
        for length in [
            1_u64, 2, 258, 259, 260, 516, 517, 1000, 65_521, 100_000, 3_000_000,
        ] {
            let mut inflated = Vec::new();
            flate2::read::ZlibDecoder::new(zeros_zlib(length).as_slice())
                .read_to_end(&mut inflated)
                .unwrap_or_else(|error| panic!("{length}: {error}"));
            assert_eq!(inflated.len() as u64, length, "{length}");
            assert!(inflated.iter().all(|&byte| byte == 0));
        }
    }

    #[test]
    fn truncation_loses_the_trailer() {
        assert!(!String::from_utf8_lossy(&truncated(400)).contains("startxref"));
    }
}
