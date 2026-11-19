//! `decode-cost OUT.jsonl`: JPEG decode time per 512² sprite on this machine.

use lt_core::pyramid::{Pyramid, TileGrid};

fn main() {
    let out = std::env::args()
        .nth(1)
        .expect("usage: decode-cost OUT.jsonl");
    let mut file = std::fs::File::create(out).expect("output opens");
    let pyramid = Pyramid::new(24_000, 16_000, TileGrid::DEFAULT);
    spike_b_atlas_compositor::decode::report(&mut file, &pyramid, 90, 64, 5)
        .expect("output writes");
}
