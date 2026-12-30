#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| veylo_base_fuzz::pattern(data));
