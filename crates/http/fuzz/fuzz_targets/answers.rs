//! Any bytes as what a server answers; the first one says in how many parts they come.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| veylo_http::said::answers(data));
