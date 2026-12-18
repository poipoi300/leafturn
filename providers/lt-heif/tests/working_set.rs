//! What the HEIF provider declares as its working set covers what libheif
//! holds while it decodes, measured as the growth of the decoding process's
//! peak resident set. libheif allocates in C++, out of a counting
//! allocator's sight, so each decode runs in a fresh child of this test
//! binary that resets its peak through `/proc/self/clear_refs`.
#![cfg(target_os = "linux")]

use std::process::Command;

use lt_format_api::{
    DecodeRequest, DecodeTarget, FormatProvider, FrameShape, FrameSink, PixelFormat, ProviderError,
};
use lt_format_host::conformance::decode;
use lt_format_host::source::{FileSource, MemorySource};
use lt_heif::HeifProvider;

/// Set in a child of this binary to the file whose decode it measures.
const MEASURE: &str = "LT_HEIF_MEASURE";

/// Starts the child's line of results: declared and measured bytes.
const RESULT: &str = "working set declared and measured:";

/// The test that measures, run again in each child.
const TEST: &str = "twelve_megapixel_decodes_hold_no_more_than_declared";

const FULL: DecodeRequest = DecodeRequest {
    index: 0,
    target: DecodeTarget::Full,
};

const PIXELS: f64 = 4032.0 * 3024.0;

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
}

/// A sink that keeps nothing: the host budgets the output frame apart from
/// the provider's working set.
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

/// A `/proc/self/status` field in bytes.
fn status_bytes(field: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let kib = status
        .lines()
        .find_map(|line| line.strip_prefix(field))
        .and_then(|rest| rest.trim().strip_suffix("kB"))
        .unwrap_or_else(|| panic!("no {field} in /proc/self/status"));
    kib.trim().parse::<u64>().unwrap() * 1024
}

/// In the child: decodes `path` and prints what its session declared and
/// what the decode added to the peak resident set. The two small fixtures
/// decode first, so that loading libheif's code does not count.
fn measure_in_this_process(path: &str) {
    let mut provider = HeifProvider::default();
    for warm_up in ["gradient-512.heic", "precision-rotated-10bit.heic"] {
        let source = FileSource::open(fixture(warm_up).as_ref()).unwrap();
        decode(&mut provider, Box::new(source), FULL, u64::MAX).unwrap();
    }
    let source = FileSource::open(path.as_ref()).unwrap();
    let mut session = provider.open(Box::new(source)).unwrap();
    let declared = session.describe().unwrap().peak_working_set;
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    let before = status_bytes("VmRSS:");
    session.decode(&FULL, &mut Discard).unwrap();
    let measured = status_bytes("VmHWM:") - before;
    println!("{RESULT} {declared} {measured}");
}

/// Declared and measured bytes for decoding `path` in a fresh child.
fn measure(path: &str) -> (u64, u64) {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
        .env(MEASURE, path)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{path}: {stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // libtest prints the test's name on the same line.
    let line = stdout
        .lines()
        .find_map(|line| line.split_once(RESULT).map(|(_, result)| result))
        .unwrap_or_else(|| panic!("{path}: no result in {stdout}"));
    let [declared, measured] = line
        .split_whitespace()
        .map(|bytes| bytes.parse().unwrap())
        .collect::<Vec<u64>>()
        .try_into()
        .unwrap();
    (declared, measured)
}

#[test]
fn twelve_megapixel_decodes_hold_no_more_than_declared() {
    if let Ok(path) = std::env::var(MEASURE) {
        measure_in_this_process(&path);
        return;
    }
    for (name, format) in [
        ("flat-4032x3024-8bit.heic", PixelFormat::Rgba8),
        ("flat-4032x3024-8bit-alpha.heic", PixelFormat::Rgba8),
        ("levels-4032x3024-10bit.heic", PixelFormat::Rgba16),
        ("flat-4032x3024-10bit-alpha.heic", PixelFormat::Rgba16),
    ] {
        let path = fixture(name);
        let source = FileSource::open(path.as_ref()).unwrap();
        let description = HeifProvider::default()
            .open(Box::new(source))
            .unwrap()
            .describe()
            .unwrap();
        assert_eq!(
            (description.width, description.height, description.format),
            (4032, 3024, format),
            "{name}"
        );
        let (declared, measured) = measure(&path);
        // libheif's decoded image alone takes 4 bytes a pixel or more.
        assert!(
            measured >= 4032 * 3024 * 4,
            "{name}: the decode added only {measured} bytes to the peak"
        );
        assert!(
            measured <= declared,
            "{name}: declared {:.2} bytes a pixel, held {:.2}",
            declared as f64 / PIXELS,
            measured as f64 / PIXELS
        );
    }
}

#[test]
fn bytes_outside_the_items_add_nothing_to_the_working_set() {
    let declared = |bytes: Vec<u8>| {
        let source = Box::new(MemorySource(bytes.into()));
        let mut session = HeifProvider::default().open(source).unwrap();
        session.describe().unwrap().peak_working_set
    };
    let photo = std::fs::read(fixture("gradient-512.heic")).unwrap();
    // As a motion photo carries its video: a top-level box after the image.
    let mut video = photo.clone();
    let size = 8u32 << 20;
    video.extend_from_slice(&size.to_be_bytes());
    video.extend_from_slice(b"mpvd");
    video.resize(photo.len() + size as usize, 0);
    assert_eq!(declared(video), declared(photo));
}
