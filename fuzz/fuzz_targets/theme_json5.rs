//! [`lt_fuzz::theme_json5`] under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = lt_fuzz::theme_json5(data);
});
