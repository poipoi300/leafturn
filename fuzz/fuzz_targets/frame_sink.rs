//! [`lt_fuzz::frame_sink`] under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = lt_fuzz::frame_sink(data);
});
