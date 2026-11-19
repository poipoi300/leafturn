//! `rung3 OUT.jsonl [PCI_DEVICE_ID]`: offscreen wgpu render and readback timings.

use lt_fx::offscreen::Offscreen;

fn main() {
    let mut args = std::env::args().skip(1);
    let out = args.next().expect("usage: rung3 OUT.jsonl [PCI_DEVICE_ID]");
    let device = args
        .next()
        .map(|id| u32::from_str_radix(id.trim_start_matches("0x"), 16).expect("hex PCI id"));
    let mut gpu = Offscreen::new(device).expect("GPU adapter");
    let mut file = std::fs::File::create(out).expect("output opens");
    spike_b_atlas_compositor::bench::report_rung3(&mut file, &mut gpu, &[1.0, 0.5], 120)
        .expect("passes run");
}
