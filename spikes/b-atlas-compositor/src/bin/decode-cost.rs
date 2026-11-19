//! `decode-cost OUT.jsonl`: JPEG decode time per 512² sprite and per whole
//! 16 MP page on this machine.

use lt_core::pyramid::{Pyramid, TileGrid};
use spike_b_atlas_compositor::decode::{report, report_page};

fn main() {
    let out = std::env::args()
        .nth(1)
        .expect("usage: decode-cost OUT.jsonl");
    let mut file = std::fs::File::create(out).expect("output opens");
    let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
    report(&mut file, &pyramid, 90, 64, 5).expect("output writes");
    report_page(&mut file, 4896, 3264, 90, 10).expect("output writes");
}
