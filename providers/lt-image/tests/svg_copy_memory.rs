//! Documents whose `use` copies would outgrow the open credit are refused
//! before usvg builds them, as a counting allocator measures it: a pattern
//! shadowed by a copy that shares its id, and `use` fan-outs within a
//! pattern nothing uses.

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;

use std::sync::atomic::Ordering;

use allocation::{LIVE, PEAK};
use lt_format_api::{ByteSource, FormatProvider as _, Limit, ProviderError, ReadError};
use lt_image::SvgProvider;

struct Memory(Vec<u8>);

impl ByteSource for Memory {
    fn len(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.0.len());
        let len = bytes.len().min(self.0.len() - start);
        bytes[..len].copy_from_slice(&self.0[start..start + len]);
        Ok(len)
    }
}

fn svg_of(body: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="10" height="10">{body}</svg>"#
    )
}

#[test]
fn copies_past_the_credit_are_refused_before_usvg_builds_them() {
    let shadowed = svg_of(&format!(
        r##"<defs><pattern id="p" width="1" height="1">{}</pattern></defs><metadata><g id="wrap"><pattern id="p"/></g></metadata><use href="#wrap"/>{}"##,
        r#"<rect width="1" height="1"/>"#.repeat(400),
        r#"<rect width="5" height="5" fill="url(#p)"/>"#.repeat(1200)
    ));
    let mut fanned = format!(
        r#"<pattern id="unused"><g id="l0"><rect width="1" height="1" style="font-family:{}"/></g>"#,
        "a".repeat(8192)
    );
    for (level, copies) in [10, 10, 10, 20].into_iter().enumerate() {
        fanned += &format!(
            r#"<g id="l{}">{}</g>"#,
            level + 1,
            format!(r##"<use href="#l{level}"/>"##).repeat(copies)
        );
    }
    fanned += "</pattern>";
    let mut report = String::new();
    for (name, svg) in [
        ("a pattern shadowed by a copy", shadowed),
        ("fan-outs in an unused pattern", svg_of(&fanned)),
    ] {
        let credit = SvgProvider::input_credit(svg.len() as u64);
        let source: Box<dyn ByteSource> = Box::new(Memory(svg.into_bytes()));
        let baseline = LIVE.load(Ordering::Relaxed);
        PEAK.store(baseline, Ordering::Relaxed);
        let opened = SvgProvider::default().open(source).map(|_| ());
        let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
        println!("{name}: {opened:?}, held {held} against a credit of {credit}");
        if opened != Err(ProviderError::LimitExceeded(Limit::Memory)) || held > credit {
            report.push_str(&format!("{name}: {opened:?}, held {held} of {credit}\n"));
        }
    }
    assert!(report.is_empty(), "{report}");
}
