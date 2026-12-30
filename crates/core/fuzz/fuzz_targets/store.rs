//! Any bytes as `core.store`. (All checks in it are right for this one, or nothing would get past them.)
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    rustmedia_core::fuzzed::store(data);
});
