//! `filtering`: one JSON line per fixture, zoom and method, comparing gamma-space
//! atlas filtering, linear-light atlas filtering and the rung-2 compositor
//! with the exact linear-light area average (#156).

use spike_b_atlas_compositor::filtering::{Fixture, measure};

fn main() {
    for fixture in Fixture::ALL {
        for zoom in [1.25, 1.5, 0.75, 0.4] {
            for row in measure(fixture, 1024, zoom) {
                println!("{row}");
            }
        }
    }
}
