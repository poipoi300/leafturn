//! [`lt_fuzz::neeview_backup`] under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = lt_fuzz::neeview_backup(data);
});
