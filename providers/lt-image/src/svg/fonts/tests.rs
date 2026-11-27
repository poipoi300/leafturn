use std::f32::consts::TAU;

use resvg::tiny_skia::PathSegment;

use super::*;

/// A glyph's outline in a font [`font`] builds: one contour of points
/// around a circle 800 units across, on the curve or every other one off it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Shape {
    Empty,
    /// A polygon of this many corners: as many lines and a close.
    Polygon(u16),
    /// This many points, every other one a control point: half as many
    /// quadratic curves and a close.
    Round(u16),
}

/// A TrueType font of `family`, 1,000 units to the em, drawing each
/// character with its shape; its `.notdef` is a square. `extra` tables are
/// added as given.
pub(crate) fn font(
    family: &str,
    glyphs: &[(char, Shape)],
    extra: &[([u8; 4], Vec<u8>)],
) -> Vec<u8> {
    let shapes: Vec<Shape> = std::iter::once(Shape::Polygon(4))
        .chain(glyphs.iter().map(|&(_, shape)| shape))
        .collect();
    let count = u16::try_from(shapes.len()).unwrap();
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    for &shape in &shapes {
        loca.extend(u32::try_from(glyf.len()).unwrap().to_be_bytes());
        glyf.extend(glyph(shape));
    }
    loca.extend(u32::try_from(glyf.len()).unwrap().to_be_bytes());
    let mut head = vec![0; 54];
    head[..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    // Long offsets in `loca`.
    head[50..52].copy_from_slice(&1u16.to_be_bytes());
    let mut hhea = vec![0; 36];
    hhea[..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&count.to_be_bytes());
    let mut maxp = 0x0000_5000u32.to_be_bytes().to_vec();
    maxp.extend(count.to_be_bytes());
    let hmtx: Vec<u8> = (0..count).flat_map(|_| [0x03, 0xE8, 0, 0]).collect();
    let mut mapped: Vec<(u32, u32)> = glyphs
        .iter()
        .zip(1..)
        .map(|(&(character, _), glyph)| (u32::from(character), glyph))
        .collect();
    mapped.sort_unstable();
    let mut cmap = Vec::new();
    for value in [0u16, 1, 3, 10] {
        cmap.extend(value.to_be_bytes());
    }
    cmap.extend(12u32.to_be_bytes());
    let groups = u32::try_from(mapped.len()).unwrap();
    cmap.extend(12u16.to_be_bytes());
    cmap.extend(0u16.to_be_bytes());
    cmap.extend((16 + 12 * groups).to_be_bytes());
    cmap.extend(0u32.to_be_bytes());
    cmap.extend(groups.to_be_bytes());
    for (character, glyph) in mapped {
        for value in [character, character, glyph] {
            cmap.extend(value.to_be_bytes());
        }
    }
    let postscript: String = family
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let mut tables = vec![
        (*b"cmap", cmap),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
        (*b"name", names(&[(1, family), (6, &postscript)])),
    ];
    tables.extend(extra.iter().cloned());
    tables.sort_unstable_by_key(|&(tag, _)| tag);
    assemble(&tables)
}

/// A database of `fonts`, its serif family `serif`.
pub(crate) fn database(fonts: Vec<Vec<u8>>, serif: &str) -> Arc<Database> {
    let mut database = Database::new();
    for data in fonts {
        database.load_font_data(data);
    }
    database.set_serif_family(serif);
    Arc::new(database)
}

/// The points of `count` corners around the glyph's circle.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the points lie within 1,000 units"
)]
fn ring(count: u16) -> impl Iterator<Item = (i16, i16)> {
    (0..count).map(move |index| {
        let angle = TAU * f32::from(index) / f32::from(count);
        (
            (500.0 + 400.0 * angle.cos()).round() as i16,
            (400.0 + 400.0 * angle.sin()).round() as i16,
        )
    })
}

/// A simple glyph of one contour.
fn glyph(shape: Shape) -> Vec<u8> {
    let points: Vec<(i16, i16, bool)> = match shape {
        Shape::Empty => return Vec::new(),
        Shape::Polygon(count) => ring(count).map(|(x, y)| (x, y, true)).collect(),
        Shape::Round(count) => ring(count)
            .zip([true, false].into_iter().cycle())
            .map(|((x, y), on)| (x, y, on))
            .collect(),
    };
    let mut data = Vec::new();
    for value in [1i16, 100, 0, 900, 800] {
        data.extend(value.to_be_bytes());
    }
    data.extend((u16::try_from(points.len()).unwrap() - 1).to_be_bytes());
    data.extend(0u16.to_be_bytes());
    data.extend(points.iter().map(|&(_, _, on)| u8::from(on)));
    for axis in [0, 1] {
        let mut last = 0i16;
        for &(x, y, _) in &points {
            let value = if axis == 0 { x } else { y };
            data.extend((value - last).to_be_bytes());
            last = value;
        }
    }
    data.resize(data.len().next_multiple_of(4), 0);
    data
}

/// A `name` table of Windows Unicode records.
fn names(records: &[(u16, &str)]) -> Vec<u8> {
    let count = u16::try_from(records.len()).unwrap();
    let mut table = Vec::new();
    for value in [0, count, 6 + 12 * count] {
        table.extend(value.to_be_bytes());
    }
    let mut strings = Vec::new();
    for &(id, text) in records {
        let encoded: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let (length, offset) = (
            u16::try_from(encoded.len()).unwrap(),
            u16::try_from(strings.len()).unwrap(),
        );
        for value in [3, 1, 0x0409, id, length, offset] {
            table.extend(value.to_be_bytes());
        }
        strings.extend(encoded);
    }
    table.extend(strings);
    table
}

/// An OpenType file of `tables`, sorted by tag.
fn assemble(tables: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let count = u16::try_from(tables.len()).unwrap();
    let mut file = 0x0001_0000u32.to_be_bytes().to_vec();
    for value in [count, 0, 0, 0] {
        file.extend(value.to_be_bytes());
    }
    let mut offset = 12 + 16 * tables.len();
    let mut data = Vec::new();
    for (tag, table) in tables {
        file.extend(tag);
        file.extend(0u32.to_be_bytes());
        file.extend(u32::try_from(offset).unwrap().to_be_bytes());
        file.extend(u32::try_from(table.len()).unwrap().to_be_bytes());
        let padded = table.len().next_multiple_of(4);
        data.extend(table);
        data.resize(data.len() + padded - table.len(), 0);
        offset += padded;
    }
    file.extend(data);
    file
}

/// An `SVG ` table without documents, enough to mark a face as drawing
/// pictures.
fn svg_table() -> Vec<u8> {
    let mut table = 0u16.to_be_bytes().to_vec();
    table.extend(10u32.to_be_bytes());
    table.extend(0u32.to_be_bytes());
    table.extend(0u16.to_be_bytes());
    table
}

fn faces(database: &Database) -> Vec<ID> {
    database.faces().map(|face| face.id).collect()
}

#[test]
fn a_built_font_has_the_glyphs_it_was_given() {
    let data = font(
        "Alpha",
        &[
            ('a', Shape::Polygon(6)),
            ('b', Shape::Round(8)),
            (' ', Shape::Empty),
        ],
        &[],
    );
    let face = Face::parse(&data, 0).unwrap();
    assert_eq!(face.number_of_glyphs(), 4);
    let a = face.glyph_index('a').unwrap();
    // Six lines, the last back to the start, and the close.
    assert_eq!(segments(&face, a), 7);
    // Four quadratic curves and the close.
    assert_eq!(segments(&face, face.glyph_index('b').unwrap()), 5);
    assert_eq!(segments(&face, face.glyph_index(' ').unwrap()), 0);
    assert_eq!(segments(&face, GlyphId(0)), 5);
    assert_eq!(face.glyph_index('z'), None);
    let database = database(vec![data], "Alpha");
    let face = database.faces().next().unwrap();
    assert_eq!(face.families[0].0, "Alpha");
}

#[test]
fn faces_that_draw_pictures_or_do_not_parse_are_left_out() {
    let plain = font("Alpha", &[('a', Shape::Polygon(3))], &[]);
    let pictured = font(
        "Beta",
        &[('a', Shape::Polygon(3))],
        &[(*b"SVG ", svg_table())],
    );
    assert!(!pictures(&plain, 0));
    assert!(pictures(&pictured, 0));
    assert!(pictures(b"not a font", 0));
    // Whatever the system has, none of it draws pictures.
    let system = system();
    for face in system.faces() {
        assert_eq!(
            system.with_face_data(face.id, pictures),
            Some(false),
            "{:?}",
            face.families
        );
    }
}

#[test]
fn a_span_takes_the_first_family_with_faces_then_the_serif_one() {
    let alpha = [('a', Shape::Polygon(3))];
    let database = database(
        vec![
            font("Alpha", &alpha, &[]),
            font("Alpha", &alpha, &[]),
            font("Beta", &alpha, &[]),
            font("Times New Roman", &alpha, &[]),
        ],
        "Beta",
    );
    let ids = faces(&database);
    let mut glyphs = Glyphs::new(Arc::clone(&database));
    assert_eq!(&*glyphs.query(Some("Alpha")).0, &ids[..2]);
    assert_eq!(&*glyphs.query(Some("Missing, 'Beta', Alpha")).0, &ids[2..3]);
    assert_eq!(&*glyphs.query(Some("Missing")).0, &ids[2..3]);
    assert_eq!(&*glyphs.query(Some("serif")).0, &ids[2..3]);
    // usvg's default family comes first when the span names none.
    assert_eq!(&*glyphs.query(None).0, &ids[3..]);
    assert_eq!(&*glyphs.query(Some("")).0, &ids[3..]);
    // Asked again, the answer is kept.
    assert_eq!(&*glyphs.query(Some("Alpha")).0, &ids[..2]);
    let mut empty = Glyphs::new(Arc::new(Database::new()));
    assert!(empty.query(Some("Alpha")).0.is_empty());
    assert_eq!(empty.glyphs(&[], (0, &['a']), &['a', 'b']), [None, None]);
}

#[test]
fn the_query_compares_names_until_one_has_faces_and_spans_keep_the_list() {
    let alpha = [('a', Shape::Polygon(3))];
    let database = database(
        vec![font("Alpha", &alpha, &[]), font("Beta", &alpha, &[])],
        "Beta",
    );
    let mut glyphs = Glyphs::new(Arc::clone(&database));
    let listed = |compared, names, bytes| Listed {
        compared,
        names,
        bytes,
    };
    assert_eq!(glyphs.query(Some("Alpha")).1, listed(1, 1, 5));
    // Up to the first name with faces; generic names hold no text.
    assert_eq!(
        glyphs.query(Some("Missing, 'Gone', Alpha, Beta")).1,
        listed(3, 4, 7 + 4 + 5 + 4)
    );
    assert_eq!(glyphs.query(Some("sans-serif, serif")).1, listed(2, 2, 0));
    // When no name has faces, the serif family is compared too.
    assert_eq!(glyphs.query(Some("Missing")).1, listed(2, 1, 7));
    // usvg's default family stands in for an empty list.
    assert_eq!(glyphs.query(None).1, listed(2, 1, 15));
    assert_eq!(glyphs.query(Some("")).1, listed(2, 1, 15));
    let mut empty = Glyphs::new(Arc::new(Database::new()));
    assert_eq!(empty.query(Some("Alpha, Beta")).1, listed(3, 2, 9));
}

#[test]
fn glyphs_come_from_the_family_while_it_has_every_character_and_from_anywhere_after() {
    let database = database(
        vec![
            font(
                "Alpha",
                &[('a', Shape::Polygon(8)), ('b', Shape::Polygon(4))],
                &[],
            ),
            font(
                "Alpha",
                &[('a', Shape::Polygon(12)), ('b', Shape::Polygon(3))],
                &[],
            ),
            font(
                "Beta",
                &[('a', Shape::Polygon(20)), ('c', Shape::Round(20))],
                &[],
            ),
        ],
        "Beta",
    );
    let ids = faces(&database);
    let mut glyphs = Glyphs::new(Arc::clone(&database));
    let alpha = glyphs.query(Some("Alpha")).0;
    let segments = |found: &[Option<Glyph>]| -> Vec<Option<(ID, u32)>> {
        found
            .iter()
            .map(|glyph| glyph.map(|glyph| (glyph.face, glyph.segments)))
            .collect()
    };
    // Every face of the family has both: each one's most complex.
    let covered = glyphs.glyphs(&alpha, (0, &['a', ' ', 'b']), &['a', ' ', 'b']);
    assert_eq!(
        segments(&covered),
        [Some((ids[1], 13)), None, Some((ids[0], 5))]
    );
    // The text element also has `c`, which the family lacks: any face's
    // most complex, and the family's `.notdef` for what no face has.
    let fallen = glyphs.glyphs(&alpha, (1, &['a', 'b', 'c', 'z']), &['a', 'b', 'c', 'z']);
    assert_eq!(
        segments(&fallen),
        [
            Some((ids[2], 21)),
            Some((ids[0], 5)),
            Some((ids[2], 11)),
            Some((ids[0], 5))
        ]
    );
    assert_eq!(fallen[3].map(|glyph| glyph.id), Some(GlyphId(0)));
    // Looked up once.
    assert_eq!(
        glyphs.glyphs(&alpha, (2, &['a', 'b', 'c']), &['c']),
        [fallen[2]]
    );
}

#[test]
fn an_outline_is_scaled_to_the_font_size_with_the_y_axis_down() {
    let alpha = database(
        vec![font(
            "Alpha",
            &[('a', Shape::Polygon(4)), (' ', Shape::Empty)],
            &[],
        )],
        "Alpha",
    );
    let face = faces(&alpha)[0];
    let glyphs = Glyphs::new(Arc::clone(&alpha));
    let glyph = |id: u16| Glyph {
        face,
        id: GlyphId(id),
        segments: 0,
    };
    let outline = glyphs.outline(glyph(1), 10.0).unwrap();
    let bounds = outline.bounds();
    assert_eq!(
        (bounds.left(), bounds.top(), bounds.right(), bounds.bottom()),
        (1.0, -8.0, 9.0, 0.0)
    );
    assert_eq!(outline.len(), 6);
    let curved = database(vec![font("Beta", &[('c', Shape::Round(8))], &[])], "Beta");
    let round = Glyphs::new(Arc::clone(&curved)).outline(
        Glyph {
            face: faces(&curved)[0],
            id: GlyphId(1),
            segments: 0,
        },
        1000.0,
    );
    assert!(
        round
            .unwrap()
            .segments()
            .any(|segment| matches!(segment, PathSegment::QuadTo(..)))
    );
    // An empty glyph, or one the face lacks, has no outline.
    assert!(glyphs.outline(glyph(2), 10.0).is_none());
    assert!(glyphs.outline(glyph(9), 10.0).is_none());
}

/// Counts outline segments of every kind, to check [`Count`] against.
#[test]
fn the_counter_counts_every_kind_of_segment() {
    let mut count = Count(0);
    count.move_to(0.0, 0.0);
    count.line_to(1.0, 0.0);
    count.quad_to(1.0, 1.0, 0.0, 1.0);
    count.curve_to(0.0, 0.5, 0.5, 0.5, 0.0, 0.0);
    count.close();
    assert_eq!(count.0, 4);
    let mut outline = Outline {
        builder: PathBuilder::new(),
        scale: 2.0,
    };
    outline.move_to(0.0, 0.0);
    outline.curve_to(1.0, 1.0, 2.0, 1.0, 3.0, 0.0);
    outline.close();
    let path = outline.builder.finish().unwrap();
    assert_eq!(
        path.points().last().map(|point| (point.x, point.y)),
        Some((6.0, -0.0))
    );
}

#[test]
fn a_text_element_is_looked_up_once_however_many_spans_it_has() {
    let database = database(
        vec![font(
            "Alpha",
            &[('a', Shape::Polygon(4)), ('b', Shape::Polygon(4))],
            &[],
        )],
        "Alpha",
    );
    let mut glyphs = Glyphs::new(Arc::clone(&database));
    let family = glyphs.query(None).0;
    let text = ['a', 'b'].repeat(500);
    glyphs.glyphs(&family, (3, &text), &['a']);
    assert_eq!(
        glyphs.take_spent(),
        PARSE_NANOS + 2 * LOOKUP_NANOS + 2 * 5 * SEGMENT_NANOS
    );
    for _ in 0..100 {
        glyphs.glyphs(&family, (3, &text), &['b']);
    }
    assert_eq!(glyphs.take_spent(), 0);
}

#[test]
fn fallback_rounds_are_bounded_by_what_is_missing_and_the_faces_that_have_it() {
    let square = Shape::Polygon(4);
    let database = database(
        vec![
            font("Alpha", &[('a', square)], &[]),
            font("Beta", &[('b', square), ('c', square)], &[]),
            font("Gamma", &[('d', square)], &[]),
        ],
        "Alpha",
    );
    let mut glyphs = Glyphs::new(Arc::clone(&database));
    let alpha = glyphs.query(Some("Alpha")).0;
    assert_eq!(glyphs.rounds(&alpha, &['a', 'a']), 1);
    // b and c are missing, and one face has them.
    assert_eq!(glyphs.rounds(&alpha, &['a', 'b', 'c']), 2);
    assert_eq!(glyphs.rounds(&alpha, &['b', 'c', 'd']), 3);
    // What no face has is not looked for again.
    assert_eq!(glyphs.rounds(&alpha, &['z']), 1);
    assert_eq!(glyphs.rounds(&[], &['a']), 0);
}

#[test]
fn every_face_is_read_once_for_the_documents_characters() {
    let square = Shape::Polygon(4);
    let database = database(
        vec![
            font("Alpha", &[('a', square)], &[]),
            font("Beta", &[('b', square), ('c', square)], &[]),
        ],
        "Alpha",
    );
    let mut glyphs = Glyphs::new(Arc::clone(&database));
    assert_eq!(glyphs.faces(), 2);
    assert_eq!(glyphs.reading(3), 2 * (PARSE_NANOS + 3 * LOOKUP_NANOS));
    glyphs.expect(vec!['a', 'b', 'c']);
    glyphs.look_anywhere(&['b']);
    // Each face is parsed once and asked for all three; three glyphs of
    // five segments are found.
    assert_eq!(
        glyphs.take_spent(),
        glyphs.reading(3) + 3 * 5 * SEGMENT_NANOS
    );
    glyphs.look_anywhere(&['a']);
    glyphs.look_anywhere(&['c', 'b']);
    assert_eq!(glyphs.take_spent(), 0);
}
