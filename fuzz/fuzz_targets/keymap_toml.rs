//! [`lt_fuzz::keymap_toml`] under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = lt_fuzz::keymap_toml(data);
});
