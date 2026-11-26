//! [`lt_fuzz::pcm_ring`] under libFuzzer.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    let _ = lt_fuzz::pcm_ring(data);
});
