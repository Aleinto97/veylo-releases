//! Any bytes as `core.sqlite3` of 0.35 and before, taken over: four bytes for how long it is, the file, and
//! the log beside it.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    rustmedia_core::fuzzed::old_store(data);
});
