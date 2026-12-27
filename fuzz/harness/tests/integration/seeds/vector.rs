//! SVG documents: one that uses each feature the renderer prices, then
//! references it must not follow, documents that fan out, and sizes past
//! the raster limits.

use image::{DynamicImage, ImageFormat};

use crate::seeds::Seeds;
use crate::seeds::media::{encode, gradient};

/// A document of `body` on a `width` × `height` canvas, one line per element
/// and one final newline, so the hygiene hooks leave it as it is.
fn svg(width: &str, height: &str, body: &[&str]) -> Vec<u8> {
    let mut text = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" \
         xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"{width}\" height=\"{height}\">\n"
    );
    for line in body {
        text.push_str(line);
        text.push('\n');
    }
    text.push_str("</svg>\n");
    text.into_bytes()
}

/// Standard base64 with padding, for `data:` URLs.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let word = chunk.iter().enumerate().fold(0_u32, |word, (at, &byte)| {
            word | u32::from(byte) << (16 - 8 * at)
        });
        for at in 0..4 {
            if at <= chunk.len() {
                let index = (word >> (18 - 6 * at)) & 0x3F;
                out.push(char::from(
                    ALPHABET[usize::try_from(index).expect("six bits")],
                ));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Nested `use` groups, `fan` copies of the one below at each of `depth`
/// levels: `fan ^ depth` copies of one rectangle in a few hundred bytes.
fn fan_out(fan: usize, depth: usize) -> Vec<String> {
    let mut lines = vec![
        "<defs>".to_owned(),
        "<rect id=\"l0\" width=\"1\" height=\"1\"/>".to_owned(),
    ];
    for level in 1..=depth {
        let copies = "<use xlink:href=\"#l".to_owned() + &(level - 1).to_string() + "\"/>";
        lines.push(format!("<g id=\"l{level}\">{}</g>", copies.repeat(fan)));
    }
    lines.push("</defs>".to_owned());
    lines.push(format!("<use xlink:href=\"#l{depth}\"/>"));
    lines
}

pub(crate) fn svgs(seeds: &mut Seeds<'_>) {
    seeds.accepted(
        "rect-16x8",
        svg(
            "16",
            "8",
            &["<rect width=\"16\" height=\"8\" fill=\"#0080ff\"/>"],
        ),
    );
    seeds.accepted(
        "paint-servers-clip-mask-marker",
        svg(
            "32",
            "24",
            &[
                "<defs>",
                "<linearGradient id=\"g\" x2=\"1\"><stop offset=\"0\" stop-color=\"red\"/><stop offset=\"1\" stop-color=\"blue\"/></linearGradient>",
                "<radialGradient id=\"r\"><stop offset=\"0.5\" stop-color=\"#0f0\" stop-opacity=\"0.5\"/></radialGradient>",
                "<pattern id=\"p\" width=\"4\" height=\"4\" patternUnits=\"userSpaceOnUse\"><circle cx=\"2\" cy=\"2\" r=\"1.5\" fill=\"url(#g)\"/></pattern>",
                "<clipPath id=\"c\"><ellipse cx=\"16\" cy=\"12\" rx=\"14\" ry=\"10\"/></clipPath>",
                "<mask id=\"m\"><rect width=\"32\" height=\"24\" fill=\"white\" opacity=\"0.75\"/></mask>",
                "<marker id=\"k\" markerWidth=\"4\" markerHeight=\"4\" refX=\"2\" refY=\"2\"><rect width=\"4\" height=\"4\"/></marker>",
                "</defs>",
                "<g clip-path=\"url(#c)\" mask=\"url(#m)\" transform=\"rotate(10 16 12)\">",
                "<rect width=\"32\" height=\"24\" fill=\"url(#p)\"/>",
                "<rect x=\"4\" y=\"4\" width=\"24\" height=\"16\" fill=\"url(#r)\"/>",
                "</g>",
                "<path d=\"M2 22 Q16 2 30 22\" fill=\"none\" stroke=\"black\" stroke-width=\"1.5\" stroke-dasharray=\"3 1\" marker-mid=\"url(#k)\"/>",
                "<polyline points=\"2,2 8,6 14,2\" fill=\"none\" stroke=\"url(#g)\" stroke-linejoin=\"round\"/>",
            ],
        ),
    );
    seeds.accepted(
        "filters-blur-morphology",
        svg(
            "24",
            "24",
            &[
                "<filter id=\"f\" x=\"-10%\" y=\"-10%\" width=\"120%\" height=\"120%\">",
                "<feGaussianBlur stdDeviation=\"1.5\" result=\"b\"/>",
                "<feMorphology in=\"b\" operator=\"dilate\" radius=\"1\"/>",
                "</filter>",
                "<rect x=\"4\" y=\"4\" width=\"16\" height=\"16\" fill=\"teal\" filter=\"url(#f)\"/>",
            ],
        ),
    );
    let png = encode(DynamicImage::ImageRgba8(gradient(4, 4)), ImageFormat::Png);
    seeds.accepted(
        "data-image-png",
        svg(
            "8",
            "8",
            &[&format!(
                "<image width=\"8\" height=\"8\" href=\"data:image/png;base64,{}\"/>",
                base64(&png)
            )],
        ),
    );
    // References the renderer must not follow: each image is dropped and
    // the rectangle still renders.
    seeds.accepted(
        "file-and-network-images-dropped",
        svg(
            "8",
            "8",
            &[
                "<image width=\"8\" height=\"8\" href=\"file:///etc/hostname\"/>",
                "<image width=\"8\" height=\"8\" xlink:href=\"https://example.invalid/a.png\"/>",
                "<image width=\"8\" height=\"8\" href=\"other.svg\"/>",
                "<rect width=\"4\" height=\"4\"/>",
            ],
        ),
    );
    seeds.rejected(
        "html-root",
        b"<!DOCTYPE html>\n<html><body><svg width=\"4\" height=\"4\"></svg></body></html>\n"
            .to_vec(),
    );
    // Ten copies at each of nine levels: a billion rectangles.
    seeds.rejected(
        "use-fan-out-ten-to-the-ninth",
        svg(
            "4",
            "4",
            &fan_out(10, 9)
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        ),
    );
    seeds.rejected(
        "entity-expansion",
        [
            "<?xml version=\"1.0\"?>\n<!DOCTYPE svg [\n<!ENTITY a \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\">\n",
            "<!ENTITY b \"&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;\">\n",
            "<!ENTITY c \"&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;\">\n",
            "<!ENTITY d \"&c;&c;&c;&c;&c;&c;&c;&c;&c;&c;&c;&c;&c;&c;&c;&c;\">\n",
            "]>\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"4\"><text>&d;</text></svg>\n",
        ]
        .concat()
        .into_bytes(),
    );
    seeds.accepted(
        "dash-of-a-hundredth-on-a-long-path",
        svg(
            "64",
            "64",
            &["<path d=\"M0 0 L64 64 L0 64 L64 0 Z\" transform=\"scale(1000)\" stroke=\"black\" stroke-dasharray=\"0.01\"/>"],
        ),
    );
    seeds.accepted(
        "blur-of-a-million",
        svg(
            "16",
            "16",
            &[
                "<filter id=\"f\"><feGaussianBlur stdDeviation=\"1000000\"/></filter>",
                "<rect width=\"16\" height=\"16\" filter=\"url(#f)\"/>",
            ],
        ),
    );
    // Scaled down to the edge and area limits; only the scaled render fits
    // the output budget.
    seeds.accepted(
        "size-1e9-square",
        svg(
            "1e9",
            "1e9",
            &["<rect width=\"1e9\" height=\"1e9\" fill=\"gray\"/>"],
        ),
    );
    seeds.rejected(
        "size-nan-and-negative",
        svg("NaN", "-8", &["<rect width=\"4\" height=\"4\"/>"]),
    );
}
