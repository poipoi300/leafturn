//! `rung2 OUT.jsonl`: CPU compositor drag-rotate timings.

use std::num::NonZeroUsize;

fn main() {
    let out = std::env::args().nth(1).expect("usage: rung2 OUT.jsonl");
    let mut file = std::fs::File::create(out).expect("output opens");
    let all = std::thread::available_parallelism().expect("CPU count");
    let threads = [NonZeroUsize::new(4).expect("non-zero"), all];
    spike_b_atlas_compositor::bench::report_rung2(&mut file, &[1.0, 0.5, 1.0 / 3.0], &threads, 120)
        .expect("output writes");
}
