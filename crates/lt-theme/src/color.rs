//! Solid sRGB projection of colours painted by the reader.

use std::{collections::BTreeMap, sync::LazyLock};

use csscolorparser::Color;

static PALETTE: LazyLock<BTreeMap<String, BTreeMap<String, String>>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../data/kit-palette.json")).expect("pinned Kit palette")
});

pub(crate) const BLACK: [u8; 4] = [0, 0, 0, 255];
pub(crate) const WHITE: [u8; 4] = [255; 4];

/// The opaque colour `t` of the way from `from` to `to` in OKLab, with `t`
/// clamped to 0..=1. Both ends keep their exact bytes.
#[must_use]
pub fn mix(from: [u8; 4], to: [u8; 4], t: f64) -> [u8; 4] {
    let t = t.clamp(0.0, 1.0);
    if t == 0.0 {
        return [from[0], from[1], from[2], 255];
    }
    if t == 1.0 {
        return [to[0], to[1], to[2], 255];
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a fraction in 0..=1 fits f32"
    )]
    let t = t as f32;
    let [l0, a0, b0, _] = unpack(from).to_oklaba();
    let [l1, a1, b1, _] = unpack(to).to_oklaba();
    let lerp = |x: f32, y: f32| x + (y - x) * t;
    Color::from_oklaba(lerp(l0, l1), lerp(a0, a1), lerp(b0, b1), 1.0)
        .clamp()
        .to_rgba8()
}

fn unpack([r, g, b, a]: [u8; 4]) -> Color {
    Color::from_rgba8(r, g, b, a)
}

pub(crate) fn opacity(rgba: [u8; 4], fraction: f32) -> [u8; 4] {
    let mut color = unpack(rgba);
    color.a *= fraction;
    color.to_rgba8()
}

fn solid(input: &str) -> Option<[u8; 4]> {
    if input.starts_with('#') || input.starts_with("hsl(") || input.starts_with("oklch(") {
        // The MVP CSS forms contain one function. Nested colour expressions
        // are outside the grammar and must not recurse through the CSS parser.
        if input.matches('(').count() > 1 {
            return None;
        }
        let color = csscolorparser::parse(input).ok()?;
        return [color.r, color.g, color.b, color.a]
            .into_iter()
            .all(f32::is_finite)
            .then(|| color.to_rgba8());
    }
    let (name, percent) = match input.split_once('/') {
        Some((name, percent)) => (name, percent.parse::<f32>().ok()?),
        None => (input, 100.0),
    };
    if !(0.0..=100.0).contains(&percent) {
        return None;
    }
    let (name, scale) = name.split_once('-').unwrap_or((name, "500"));
    let color = match name.to_ascii_lowercase().as_str() {
        "black" => BLACK,
        "white" => WHITE,
        name => {
            let shades = PALETTE.get(name)?;
            let hsl = shades.get(scale).unwrap_or(&shades["500"]);
            csscolorparser::parse(hsl).ok()?.to_rgba8()
        }
    };
    Some(opacity(color, percent / 100.0))
}

fn angle(text: &str) -> bool {
    if let Some(degrees) = text.strip_suffix("deg") {
        return degrees.trim().parse::<f32>().is_ok_and(f32::is_finite);
    }
    let Some(direction) = text.strip_prefix("to ") else {
        return false;
    };
    matches!(
        direction.split_whitespace().collect::<Vec<_>>().as_slice(),
        ["top" | "bottom" | "left" | "right"]
            | ["top" | "bottom", "left" | "right"]
            | ["left" | "right", "top" | "bottom"]
    )
}

fn stop(text: &str) -> Option<[u8; 4]> {
    let mut parts = text.split_whitespace();
    let color = solid(parts.next()?)?;
    if let Some(position) = parts.next() {
        let position = position.strip_suffix('%')?.parse::<f32>().ok()?;
        if !position.is_finite() || parts.next().is_some() {
            return None;
        }
    }
    Some(color)
}

pub(crate) fn parse(input: &str) -> Option<[u8; 4]> {
    let input = input.trim().to_ascii_lowercase();
    let Some(body) = input.strip_prefix("linear-gradient(") else {
        return solid(&input);
    };
    // Kit gradient stops use hex or palette names; neither contains a comma.
    let mut parts = body.strip_suffix(')')?.split(',').map(str::trim);
    let first = parts.next()?;
    let first = if angle(first) { parts.next()? } else { first };
    let from = stop(first)?;
    stop(parts.next()?)?;
    parts.next().is_none().then_some(from)
}

/// `source` composited over an opaque sRGB `base`, as the reader paints
/// translucent tokens over their surface.
#[must_use]
pub fn over(source: [u8; 4], base: [u8; 4]) -> [u8; 4] {
    let s = unpack(source);
    let b = unpack(base);
    let blend = |s_channel, b_channel| s_channel * s.a + b_channel * (1.0 - s.a);
    Color::new(blend(s.r, b.r), blend(s.g, b.g), blend(s.b, b.b), 1.0).to_rgba8()
}

/// The WCAG 2 contrast ratio of two opaque sRGB colours, from 1 to 21.
#[must_use]
pub fn contrast(a: [u8; 4], b: [u8; 4]) -> f32 {
    let luminance = |rgba| {
        let [r, g, b, _] = unpack(rgba).to_linear_rgba();
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let a = luminance(a);
    let b = luminance(b);
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `#RRGGBB` for an opaque colour, `#RRGGBBAA` otherwise.
#[must_use]
pub fn hex([r, g, b, a]: [u8; 4]) -> String {
    if a == 255 {
        format!("#{r:02X}{g:02X}{b:02X}")
    } else {
        format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    }
}
