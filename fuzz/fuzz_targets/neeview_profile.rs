//! [`lt_fuzz::neeview_profile`] under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = lt_fuzz::neeview_profile(data);
});
