#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| veylo_type_fuzz::typeface(data));
