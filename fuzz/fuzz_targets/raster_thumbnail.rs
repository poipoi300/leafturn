//! [`lt_fuzz::raster_thumbnail`] under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = lt_fuzz::raster_thumbnail(data);
});
