//! A GIF whose XMP and ICC data alone would pass the host's working set is
//! refused by every installed provider before a decoder gathers it, as a
//! counting allocator measures the open through the registry (RFC 163).

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use allocation::{LIVE, PEAK};
use lt_format_api::{FormatProvider, Limit, ProviderError};
use lt_format_host::registry::{Executor, Registration, Registry};
use lt_format_host::source::MemorySource;
use lt_image::fixtures::{self, BLUE, Frame, RED};
use lt_image::{AnimatedProvider, ImageProvider};

const MIB: usize = 1 << 20;

/// An application extension named `name` carrying `len` bytes in
/// sub-blocks of 255.
fn application(name: &[u8; 11], len: usize) -> Vec<u8> {
    let mut out = vec![0x21, 0xff, 11];
    out.extend_from_slice(name);
    for _ in 0..len / 255 {
        out.push(255);
        out.extend_from_slice(&[0x41; 255]);
    }
    out.push(0);
    out
}

#[test]
fn gif_metadata_past_the_budget_is_refused_before_any_decoder_gathers_it() {
    let frames = [
        Frame::solid(0, 0, 16, 16, RED, 10),
        Frame::solid(0, 0, 16, 16, BLUE, 10),
    ];
    let plain = fixtures::gif(16, 16, &frames, None);
    // The first block follows the header, the screen descriptor and its
    // global colour table.
    let flags = plain[10];
    let first = 13
        + if flags & 0x80 == 0 {
            0
        } else {
            3 << ((flags & 7) + 1)
        };
    let metadata = [
        application(b"XMP DataXMP", 40 * MIB),
        application(b"ICCRGBG1012", 40 * MIB),
    ]
    .concat();
    let file: Arc<[u8]> = [&plain[..first], &metadata, &plain[first..]]
        .concat()
        .into();

    // The still provider alone, as the registry falls back to it.
    let source = Box::new(MemorySource(Arc::clone(&file)));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let refused = ImageProvider::reader().open(source).map(|_| ());
    let held = PEAK.load(Ordering::Relaxed) - baseline;
    println!("the still provider held {held} bytes: {refused:?}");
    assert_eq!(refused, Err(ProviderError::LimitExceeded(Limit::Memory)));
    assert!(held < 2 * MIB, "the still provider held {held} bytes");

    let mut registry = Registry::default();
    for provider in [
        Box::new(AnimatedProvider::default()) as Box<dyn FormatProvider>,
        Box::new(ImageProvider::reader()),
    ] {
        registry
            .register(Registration {
                provider,
                executor: Executor::Builtin,
                priority: 0,
            })
            .unwrap();
    }
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let opened = registry
        .open(Some("big.gif"), || {
            Box::new(MemorySource(Arc::clone(&file)))
        })
        .map(|_| ());
    let held = PEAK.load(Ordering::Relaxed) - baseline;
    println!(
        "the registry held {held} bytes: {:?}",
        opened.as_ref().err()
    );
    assert!(opened.is_err());
    assert!(held < 2 * MIB, "the registry held {held} bytes");
}
