//! [`lt_fuzz::zip_archive`] under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = lt_fuzz::zip_archive(data);
});
