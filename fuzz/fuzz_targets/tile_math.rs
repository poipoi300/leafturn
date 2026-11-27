//! [`lt_fuzz::tile_math`] under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = lt_fuzz::tile_math(data);
});
