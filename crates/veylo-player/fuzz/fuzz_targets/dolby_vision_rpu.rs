#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    veylo_player_fuzz::dolby_vision_rpu(data);
});
