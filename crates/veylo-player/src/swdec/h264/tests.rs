//! Small clips whose pictures are known (`clips/make.py`), whole and damaged.

use super::*;
use crate::swdec::clips::{self, clip, open, play, Clip};

const CLIPS: [Clip; 4] = [
    clip!("frames", 14, Some(0x93bd_b8c0_0bd9_b5f7), 150),
    // Pairs of macroblocks.
    clip!("pairs", 12, Some(0xb64f_231a_3374_2fd0), 150),
    // Pictures of two fields among whole ones.
    clip!("fields", 14, Some(0x812a_7f6e_7f73_56cc), 150),
    // 10 bits, in pairs.
    clip!("deep", 10, Some(0x7465_eeac_a6f9_d50c), 100),
];
fn make(track: &VideoTrackInfo, threads: usize) -> Box<dyn VideoDecoder> {
    Box::new(H264Decoder::with_threads(track, threads).unwrap())
}

#[test]
fn every_picture_is_the_right_one() {
    clips::whole(&CLIPS, make);
}
#[test]
fn a_jump_shows_what_the_whole_film_does() {
    // (The times of that clip are not what its pictures' order says.)
    clips::jumps(CLIPS.iter().filter(|clip| clip.name != "fields"), make);
}
#[test]
fn damage_does_no_harm() {
    clips::damage(&CLIPS, make, &GIVEN_UP, 4, 1);
}

/// The other field of the last picture is missing: the one there is shows for both.
#[test]
fn a_field_alone_is_a_picture() {
    let (track, packets) = open(&CLIPS[2]);
    let mut decoder = H264Decoder::new(&track).unwrap();
    let frames = play(&mut decoder, &packets[..1]);
    let [frame] = &frames[..] else {
        panic!("{} pictures", frames.len());
    };
    let line = |y: usize| &frame.y_plane[y * 64..][..64];
    assert!((0..32).all(|y| line(2 * y) == line(2 * y + 1)));
    assert!(line(0) != line(20), "there is something on it");
    // With both, the lines of the second one are its own.
    let frames = play(&mut decoder, &packets[..2]);
    assert_eq!(frames.len(), 1);
    let whole = &frames[0].y_plane;
    assert!((0..32).all(|y| whole[128 * y..][..64] == *line(2 * y)));
    assert!((0..32).any(|y| whole[128 * y + 64..][..64] != *line(2 * y)));
}
