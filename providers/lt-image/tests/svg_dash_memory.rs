//! What rendering an SVG declares covers what tiny-skia holds stroking a
//! dashed path where it is drawn, as a counting allocator measures it:
//! every dash's outline and the edges filling it builds.

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;

use std::sync::atomic::Ordering;

use allocation::{LIVE, PEAK};
use lt_format_api::{
    ByteSource, DecodeRequest, DecodeTarget, FormatProvider, FrameShape, FrameSink, ProviderError,
    ReadError,
};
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

/// A sink that keeps nothing, so that only the session's memory counts.
struct Discard;

impl FrameSink for Discard {
    fn reserve(&mut self, _: FrameShape) -> Result<(), ProviderError> {
        Ok(())
    }

    fn write_rows(&mut self, _: u32, _: &[u8]) -> Result<(), ProviderError> {
        Ok(())
    }

    fn commit(&mut self) -> Result<(), ProviderError> {
        Ok(())
    }
}

/// What rendering `svg` declares, and the most it holds beyond opening.
fn measure(svg: String) -> (u64, u64) {
    let mut session = SvgProvider::default()
        .open(Box::new(Memory(svg.into_bytes())))
        .unwrap();
    let declared = session.describe().unwrap().peak_working_set;
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let request = DecodeRequest {
        index: 0,
        target: DecodeTarget::Full,
    };
    session.decode(&request, &mut Discard).unwrap();
    (declared, (PEAK.load(Ordering::Relaxed) - baseline) as u64)
}

#[test]
fn drawing_dashes_holds_no_more_than_declared() {
    // 100 lines across a 1,000 pixel square, each cut into 100 dashes,
    // and as many curves, whose dashes are pieces of curves.
    let lines: String = (0..100)
        .map(|line| format!("M0 {} H1000", 5 + line * 10))
        .collect();
    let curves: String = (0..100)
        .map(|line| format!("M0 {0} Q500 {1} 1000 {0}", 5 + line * 10, 13 + line * 10))
        .collect();
    let cases = [
        (&lines, 4, "round"),
        (&lines, 12, "round"),
        (&lines, 4, "butt"),
        (&lines, 8, "square"),
        (&curves, 4, "round"),
        (&curves, 4, "butt"),
    ];
    for (lines, pen, cap) in cases {
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000"><path d="{lines}" fill="none" stroke="black" stroke-width="{pen}" stroke-linecap="{cap}" stroke-dasharray="1 9"/></svg>"#
        );
        let (declared, held) = measure(svg);
        assert!(held <= declared, "{pen} {cap}: held {held} of {declared}");
    }
}
