//! The faces SVG text draws with, and the glyphs usvg 0.46 may draw.
//!
//! usvg picks a span's face with `fontdb`'s query: of the first family in
//! the span's `font-family` list, then of the serif family, that has any
//! face, the face best matching the span's weight, style and stretch. It
//! shapes the span's whole chunk with that face; when a character is
//! missing, it shapes the chunk again with the first other face that has
//! it and, when that face has every character, draws the chunk with it. So
//! a span's glyphs come from its family when every face of the family has
//! every character of the text element, and could come from any face
//! otherwise; a character no face has is drawn as the family's `.notdef`.
//! Shaping may substitute a glyph of the same face, taken here to be no
//! more complex than the character's own.
//!
//! A glyph's outline is cached once per face and copied into its span's
//! path, so what it holds follows the outline's segments. Faces with color
//! glyphs (`COLR`, `SVG `, `CBDT`, `sbix`) draw pictures and nested
//! documents instead, which this cannot price, so they are left out.
//!
//! Looking glyphs up takes time too: every face is read once for the
//! document's characters, and the time spent is kept for the survey to
//! count.
//!
//! usvg's query compares each name of the list, in order, with the family
//! names of every face, until a name has faces. The survey looks each name
//! up once in an index of the faces' family names instead, and reports how
//! many names the query compares and how many each span keeps.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use resvg::tiny_skia::{Path, PathBuilder};
use resvg::usvg::fontdb::{Database, Family, ID, Source};
use svgtypes::FontFamily;
use ttf_parser::{Face, GlyphId, OutlineBuilder};

/// The family usvg falls back to before the serif one.
const DEFAULT_FAMILY: &str = "Times New Roman";
/// What reading fonts takes, in nanoseconds, rounded up from a system of
/// 826 faces: parsing a face took 9.4 µs, looking a character up 57 ns,
/// and an outline's segments at most 283 ns each with its face parsed.
const PARSE_NANOS: u64 = 16_384;
const LOOKUP_NANOS: u64 = 64;
const SEGMENT_NANOS: u64 = 64;

/// The system's fonts, without faces that draw color glyphs or that
/// cannot be read.
pub(super) fn system() -> Database {
    let mut database = Database::new();
    database.load_system_fonts();
    let pictured: Vec<ID> = database
        .faces()
        .map(|face| face.id)
        .filter(|&id| database.with_face_data(id, pictures) != Some(false))
        .collect();
    for id in pictured {
        database.remove_face(id);
    }
    database
}

/// Keep font bytes available across confinement without reopening any files.
pub(super) fn snapshot(system: &Database) -> Database {
    snapshot_with_budget(system, 256 << 20)
}

fn snapshot_with_budget(system: &Database, mut remaining: usize) -> Database {
    let mut database = Database::new();
    database.set_serif_family(system.family_name(&Family::Serif));
    database.set_sans_serif_family(system.family_name(&Family::SansSerif));
    database.set_cursive_family(system.family_name(&Family::Cursive));
    database.set_fantasy_family(system.family_name(&Family::Fantasy));
    database.set_monospace_family(system.family_name(&Family::Monospace));

    let generic = [
        Family::Serif,
        Family::SansSerif,
        Family::Cursive,
        Family::Fantasy,
        Family::Monospace,
    ]
    .map(|family| system.family_name(&family).to_owned());
    let mut ordered = BTreeMap::new();
    for face in system.faces() {
        if let Some(path) = font_path(&face.source) {
            let is_generic = face.families.iter().any(|(name, _)| generic.contains(name));
            ordered.insert((!is_generic, path), face.id);
        }
    }

    // Retain generic-family files first, then choose by path when the font
    // collection is larger than the worker's independent font budget.
    let mut files = HashMap::new();
    for ((_, path), id) in ordered {
        files.entry(path).or_insert_with(|| {
            system.with_face_data(id, |bytes, _| {
                if bytes.len() > remaining {
                    return None;
                }
                remaining -= bytes.len();
                Some(Arc::new(bytes.to_vec()))
            })?
        });
    }

    // Preserve the original fallback order among the retained faces.
    for face in system.faces() {
        if let Some(bytes) = font_path(&face.source)
            .and_then(|path| files.get(path))
            .and_then(Option::as_ref)
            && !pictures(bytes, face.index)
        {
            let mut face = face.clone();
            face.source = Source::Binary(bytes.clone());
            database.push_face_info(face);
        }
    }
    database
}

fn font_path(source: &Source) -> Option<&std::path::Path> {
    match source {
        Source::File(path) | Source::SharedFile(path, _) => Some(path),
        Source::Binary(_) => None,
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;

    #[test]
    fn snapshot_selects_generic_then_path_order_and_preserves_fallback_order() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = include_bytes!("../../../../fixtures/svg/worker-glyph.ttf");
        let mut fonts = Database::new();
        fonts.set_serif_family("Preferred");
        for (name, file) in [
            ("Fallback B", "b.ttf"),
            ("Fallback A", "a.ttf"),
            ("Preferred", "z.ttf"),
        ] {
            let path = dir.path().join(file);
            std::fs::write(&path, bytes).unwrap();
            fonts.load_font_file(path).unwrap();
            let mut face = fonts.faces().last().unwrap().clone();
            fonts.remove_face(face.id);
            face.families[0].0 = name.to_owned();
            fonts.push_face_info(face);
        }
        let retained = snapshot_with_budget(&fonts, bytes.len() * 2);
        let names: Vec<_> = retained
            .faces()
            .map(|face| face.families[0].0.as_str())
            .collect();
        assert_eq!(names, ["Fallback A", "Preferred"]);
        assert!(
            retained
                .faces()
                .all(|face| matches!(face.source, Source::Binary(_)))
        );
    }
}

/// Whether a face draws color glyphs, or does not parse at all.
fn pictures(data: &[u8], index: u32) -> bool {
    Face::parse(data, index).map_or(true, |face| {
        let tables = face.tables();
        tables.colr.is_some()
            || tables.svg.is_some()
            || tables.cbdt.is_some()
            || tables.sbix.is_some()
    })
}

/// A glyph usvg may draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Glyph {
    pub face: ID,
    pub id: GlyphId,
    /// Segments of its outline, each close counted.
    pub segments: u32,
}

/// What a family draws for a character: its most complex glyph, and
/// whether every face of the family has one.
#[derive(Clone, Copy, Debug, Default)]
struct Drawn {
    heaviest: Option<Glyph>,
    everywhere: bool,
}

/// What usvg makes of a `font-family` value besides the family it picks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Listed {
    /// Names the query compares with every face: those up to the first
    /// with faces, or every one and the serif family when none has.
    pub compared: u64,
    /// Names each span keeps in its parsed list.
    pub names: u64,
    /// Bytes of those names' text.
    pub bytes: u64,
}

/// Glyph lookups for one document.
pub(super) struct Glyphs {
    database: Arc<Database>,
    /// The faces of each family name, in the database's order, indexed when
    /// first needed.
    named: Option<HashMap<String, Vec<ID>>>,
    /// The family usvg picks for each `font-family` value, by its faces,
    /// and what it makes of the value. An empty value stands for none, as
    /// both take usvg's default family.
    families: HashMap<String, (Arc<[ID]>, Listed)>,
    /// What each family draws, by its first face and the character.
    drawn: HashMap<(ID, char), Drawn>,
    /// The most complex glyph any face has for each character.
    anywhere: HashMap<char, Option<Glyph>>,
    /// The faces that have each character, as bits in the database's
    /// order.
    holders: HashMap<char, Box<[u64]>>,
    /// Whether a family has every character of a text element, by the
    /// family's first face and the element's key.
    covered: HashMap<(ID, u32), bool>,
    /// Characters to look up in every face with the first that needs it,
    /// so the faces are read once.
    expected: Vec<char>,
    /// Nanoseconds spent reading fonts and not yet taken.
    spent: u64,
    /// `font-family` values looked up by their text.
    #[cfg(test)]
    pub(super) queried: u64,
}

impl Glyphs {
    pub(super) fn new(database: Arc<Database>) -> Self {
        Self {
            database,
            named: None,
            families: HashMap::new(),
            drawn: HashMap::new(),
            anywhere: HashMap::new(),
            holders: HashMap::new(),
            covered: HashMap::new(),
            expected: Vec::new(),
            spent: 0,
            #[cfg(test)]
            queried: 0,
        }
    }

    /// Looks `characters` up in every face with the first character that
    /// must be.
    pub(super) fn expect(&mut self, characters: Vec<char>) {
        self.expected = characters;
    }

    /// Faces in the database.
    pub(super) fn faces(&self) -> u64 {
        self.database.len() as u64
    }

    /// What reading every face for `characters` would take, without
    /// reading them.
    pub(super) fn reading(&self, characters: usize) -> u64 {
        self.faces().saturating_mul(
            PARSE_NANOS.saturating_add((characters as u64).saturating_mul(LOOKUP_NANOS)),
        )
    }

    /// Nanoseconds spent reading fonts since the last call.
    pub(super) fn take_spent(&mut self) -> u64 {
        std::mem::take(&mut self.spent)
    }

    /// The faces of the family usvg draws a span declaring `font-family:
    /// value` with, none when no family has faces, and what usvg makes of
    /// the value besides.
    pub(super) fn query(&mut self, value: Option<&str>) -> (Arc<[ID]>, Listed) {
        #[cfg(test)]
        {
            self.queried += 1;
        }
        let value = value.unwrap_or_default();
        if let Some((faces, listed)) = self.families.get(value) {
            return (Arc::clone(faces), *listed);
        }
        let mut names = svgtypes::parse_font_families(value).unwrap_or_default();
        if names.is_empty() {
            names.push(FontFamily::Named(DEFAULT_FAMILY.into()));
        }
        let mut listed = Listed {
            compared: 0,
            names: names.len() as u64,
            bytes: names
                .iter()
                .map(|name| match name {
                    FontFamily::Named(name) => name.len() as u64,
                    _ => 0,
                })
                .sum(),
        };
        names.push(FontFamily::Serif);
        let database = &self.database;
        let named = self.named.get_or_insert_with(|| index(database));
        let mut faces: Arc<[ID]> = Arc::from([]);
        for name in &names {
            listed.compared += 1;
            let family = match name {
                FontFamily::Serif => Family::Serif,
                FontFamily::SansSerif => Family::SansSerif,
                FontFamily::Cursive => Family::Cursive,
                FontFamily::Fantasy => Family::Fantasy,
                FontFamily::Monospace => Family::Monospace,
                FontFamily::Named(name) => Family::Name(name),
            };
            if let Some(found) = named.get(database.family_name(&family)) {
                faces = found.as_slice().into();
                break;
            }
        }
        self.families
            .insert(value.to_owned(), (Arc::clone(&faces), listed));
        (faces, listed)
    }

    /// The glyph usvg may draw for each of `characters` in a span of
    /// `family`, when `text` is every character of its text element, keyed
    /// by the element: the family's most complex for each, or any face's
    /// when the family lacks one of `text`. `None` for a character nothing
    /// draws.
    pub(super) fn glyphs(
        &mut self,
        family: &[ID],
        (key, text): (u32, &[char]),
        characters: &[char],
    ) -> Vec<Option<Glyph>> {
        let Some(&first) = family.first() else {
            return vec![None; characters.len()];
        };
        let covered = if let Some(&covered) = self.covered.get(&(first, key)) {
            covered
        } else {
            self.look_in(family, text);
            let covered = text
                .iter()
                .filter(|character| !character.is_whitespace())
                .all(|&character| self.drawn[&(first, character)].everywhere);
            self.covered.insert((first, key), covered);
            covered
        };
        if covered {
            return characters
                .iter()
                .map(|&character| self.drawn[&(first, character)].heaviest)
                .collect();
        }
        self.look_anywhere(characters);
        let notdef = self.notdef(family);
        characters
            .iter()
            .map(|character| self.anywhere[character].or(notdef))
            .collect()
    }

    /// Looks up what `family` draws for every character of `text` not yet
    /// looked up, one face at a time.
    fn look_in(&mut self, family: &[ID], text: &[char]) {
        let first = family[0];
        let mut missing: Vec<char> = text
            .iter()
            .copied()
            .filter(|&character| !self.drawn.contains_key(&(first, character)))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        if missing.is_empty() {
            return;
        }
        let mut found = vec![
            Drawn {
                heaviest: None,
                everywhere: true,
            };
            missing.len()
        ];
        let mut spent = 0u64;
        for &face in family {
            self.database.with_face_data(face, |data, index| {
                spent = spent.saturating_add(PARSE_NANOS);
                let Ok(parsed) = Face::parse(data, index) else {
                    return;
                };
                for (character, drawn) in missing.iter().zip(&mut found) {
                    spent = spent.saturating_add(LOOKUP_NANOS);
                    match glyph(&parsed, face, *character) {
                        Some(glyph) => {
                            spent = spent.saturating_add(outlining(glyph));
                            drawn.heaviest = heavier(drawn.heaviest, glyph);
                        }
                        None => drawn.everywhere = false,
                    }
                }
            });
        }
        self.spent = self.spent.saturating_add(spent);
        for (character, drawn) in missing.into_iter().zip(found) {
            self.drawn.insert((first, character), drawn);
        }
    }

    /// Looks up, for every character of `characters` not yet looked up,
    /// the most complex glyph any face has and the faces that have one,
    /// one face at a time. The survey looks up every character of the
    /// document at once, so the faces are read once.
    pub(super) fn look_anywhere(&mut self, characters: &[char]) {
        let mut missing: Vec<char> = characters
            .iter()
            .copied()
            .filter(|character| !self.anywhere.contains_key(character))
            .collect();
        if missing.is_empty() {
            return;
        }
        missing.append(&mut self.expected);
        missing.retain(|character| !self.anywhere.contains_key(character));
        missing.sort_unstable();
        missing.dedup();
        let words = self.database.len().div_ceil(64);
        let mut found = vec![None; missing.len()];
        let mut holders = vec![vec![0u64; words]; missing.len()];
        let mut spent = 0u64;
        for (position, face) in self.database.faces().enumerate() {
            self.database.with_face_data(face.id, |data, index| {
                spent = spent.saturating_add(PARSE_NANOS);
                let Ok(parsed) = Face::parse(data, index) else {
                    return;
                };
                for ((character, heaviest), held) in
                    missing.iter().zip(&mut found).zip(&mut holders)
                {
                    spent = spent.saturating_add(LOOKUP_NANOS);
                    if let Some(glyph) = glyph(&parsed, face.id, *character) {
                        spent = spent.saturating_add(outlining(glyph));
                        *heaviest = heavier(*heaviest, glyph);
                        held[position / 64] |= 1 << (position % 64);
                    }
                }
            });
        }
        self.spent = self.spent.saturating_add(spent);
        for ((character, heaviest), held) in missing.into_iter().zip(found).zip(holders) {
            self.anywhere.insert(character, heaviest);
            self.holders.insert(character, held.into_boxed_slice());
        }
    }

    /// How many times usvg may shape a span drawn with `family` whose
    /// chunk holds `characters`: once with the family's face, and once
    /// more for each face it falls back to. Each fallback is a face not
    /// used yet that has a character still missing, so there are at most
    /// as many as such characters, and as faces that have any of them.
    /// None when no family has faces, as usvg then shapes nothing.
    pub(super) fn rounds(&mut self, family: &[ID], characters: &[char]) -> u64 {
        let Some(&first) = family.first() else {
            return 0;
        };
        self.look_in(family, characters);
        let mut missing: Vec<char> = characters
            .iter()
            .copied()
            .filter(|character| !self.drawn[&(first, *character)].everywhere)
            .collect();
        missing.sort_unstable();
        missing.dedup();
        if missing.is_empty() {
            return 1;
        }
        self.look_anywhere(&missing);
        let mut held = vec![0u64; self.database.len().div_ceil(64)];
        for character in &missing {
            for (word, bits) in held.iter_mut().zip(self.holders[character].iter()) {
                *word |= bits;
            }
        }
        let holders: u64 = held.iter().map(|word| u64::from(word.count_ones())).sum();
        1 + (missing.len() as u64).min(holders)
    }

    /// The most complex `.notdef` among `family`'s faces.
    fn notdef(&self, family: &[ID]) -> Option<Glyph> {
        family.iter().fold(None, |heaviest, &face| {
            self.database
                .with_face_data(face, |data, index| {
                    let parsed = Face::parse(data, index).ok()?;
                    Some(Glyph {
                        face,
                        id: GlyphId(0),
                        segments: segments(&parsed, GlyphId(0)),
                    })
                })
                .flatten()
                .map_or(heaviest, |glyph| heavier(heaviest, glyph))
        })
    }

    /// `glyph`'s outline at `size` user units to the em, as usvg places it
    /// at the origin.
    pub(super) fn outline(&self, glyph: Glyph, size: f32) -> Option<Path> {
        self.database
            .with_face_data(glyph.face, |data, index| {
                let face = Face::parse(data, index).ok()?;
                let mut outline = Outline {
                    builder: PathBuilder::new(),
                    scale: size / f32::from(face.units_per_em()),
                };
                face.outline_glyph(glyph.id, &mut outline)?;
                outline.builder.finish()
            })
            .flatten()
    }
}

/// The faces of each family name in `database`, in its order.
fn index(database: &Database) -> HashMap<String, Vec<ID>> {
    let mut named: HashMap<String, Vec<ID>> = HashMap::new();
    for face in database.faces() {
        for (family, _) in &face.families {
            let faces = named.entry(family.clone()).or_default();
            if faces.last() != Some(&face.id) {
                faces.push(face.id);
            }
        }
    }
    named
}

/// `face`'s glyph for `character` and its segments, when it has one.
fn glyph(face: &Face, id: ID, character: char) -> Option<Glyph> {
    let glyph = face.glyph_index(character)?;
    Some(Glyph {
        face: id,
        id: glyph,
        segments: segments(face, glyph),
    })
}

/// What counting `glyph`'s outline took.
fn outlining(glyph: Glyph) -> u64 {
    u64::from(glyph.segments).saturating_mul(SEGMENT_NANOS)
}

/// The more complex of a glyph found so far and another.
fn heavier(found: Option<Glyph>, glyph: Glyph) -> Option<Glyph> {
    Some(match found {
        Some(found) if found.segments >= glyph.segments => found,
        _ => glyph,
    })
}

/// Segments of a glyph's outline, closes included; none for a glyph
/// without one.
fn segments(face: &Face, glyph: GlyphId) -> u32 {
    let mut count = Count(0);
    face.outline_glyph(glyph, &mut count);
    count.0
}

struct Count(u32);

impl OutlineBuilder for Count {
    fn move_to(&mut self, _: f32, _: f32) {}

    fn line_to(&mut self, _: f32, _: f32) {
        self.0 = self.0.saturating_add(1);
    }

    fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {
        self.0 = self.0.saturating_add(1);
    }

    fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {
        self.0 = self.0.saturating_add(1);
    }

    fn close(&mut self) {
        self.0 = self.0.saturating_add(1);
    }
}

/// An outline in user units, the y axis pointing down as usvg flips it.
struct Outline {
    builder: PathBuilder,
    scale: f32,
}

impl OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.builder.move_to(x * self.scale, -y * self.scale);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.builder.line_to(x * self.scale, -y * self.scale);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let s = self.scale;
        self.builder.quad_to(x1 * s, -y1 * s, x * s, -y * s);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let s = self.scale;
        self.builder
            .cubic_to(x1 * s, -y1 * s, x2 * s, -y2 * s, x * s, -y * s);
    }

    fn close(&mut self) {
        self.builder.close();
    }
}

#[cfg(test)]
pub(super) mod tests;
