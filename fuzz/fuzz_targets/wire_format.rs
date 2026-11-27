//! [`lt_fuzz::wire_format`] under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = lt_fuzz::wire_format(data);
});
