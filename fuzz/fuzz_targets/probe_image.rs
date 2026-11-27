//! [`lt_fuzz::probe_image`] under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = lt_fuzz::probe_image(data);
});
