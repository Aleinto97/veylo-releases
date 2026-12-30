//! Small clips whose pictures are known (`clips/make.sh`), whole and damaged.
//! (More of it is in the comparison with every public stream, by `examples/pictures.rs`.)

use super::*;
use crate::swdec::clips::{self, clip, open, play, sum, Clip};

const CLIPS: [Clip; 5] = [
    // With pictures that are not shown.
    clip!("frames", 16, Some(0x795e_c190_fa29_09e5), 100),
    // Motions that lead far out of the picture; its coefficients in four parts.
    clip!("shaken", 14, Some(0x7d26_594a_b394_1752), 30),
    // Between the samples in two steps and in halves only; the simple filter.
    clip!("plain", 10, Some(0x1208_a9c9_8424_a86f), 100),
    clip!("simple", 10, Some(0x895d_9304_95be_4adf), 100),
    // Hardly anything is left out of it.
    clip!("fine", 4, Some(0xc0ee_1248_4ae8_9c40), 60),
];
fn make(track: &VideoTrackInfo, threads: usize) -> Box<dyn VideoDecoder> {
    Box::new(Vp8Decoder::with_threads(track, threads).unwrap())
}

#[test]
fn every_picture_is_the_right_one() {
    clips::whole(&CLIPS, make);
}
#[test]
fn a_jump_shows_what_the_whole_film_does() {
    clips::jumps(&CLIPS, make);
}
#[test]
fn damage_does_no_harm() {
    clips::damage(&CLIPS, make, &GIVEN_UP, 0, 0);
}

/// A key picture by itself is that of the film, but for the filter over its edges; no other picture
/// is made by itself.
#[test]
fn key_pictures_come_alone() {
    for clip in &CLIPS {
        let (track, packets) = open(clip);
        let first = &play(&mut *make(&track, 1), &packets)[0];
        let ([wide, high], planes) = key::key_picture(&packets[0].data).expect("a key picture");
        assert_eq!([wide as u32, high as u32], [first.width, first.height]);
        // (Its last squares are whole ones.)
        let whole = [wide, high].map(|n| n.next_multiple_of(16));
        let sizes = planes.each_ref().map(Vec::len);
        let chroma = whole[0] * whole[1] / 4;
        assert_eq!(sizes, [4 * chroma, chroma, chroma], "{}", clip.name);
        let far = clips::far(first, &planes[0], whole[0], 8);
        assert!(far < 2 * (wide * high) as u64, "{}: {far} off", clip.name);
        assert!(key::key_picture(&packets[1].data).is_err(), "{}", clip.name);
    }
}

/// A picture is as large as it is, whatever those before it were, and has nothing of them.
#[test]
fn sizes_change() {
    let (track, _) = open(&CLIPS[0]);
    let mut decoder = make(&track, 2);
    for clip in CLIPS.iter().chain(&CLIPS) {
        let (track, packets) = open(clip);
        let frames = play(&mut *decoder, &packets);
        assert_eq!(Some(sum(&frames)), clip.sum, "{}", clip.name);
        let size = |f: &VideoFrame| (f.width, f.height) == (track.width, track.height);
        assert!(frames.iter().all(size), "{}", clip.name);
    }
}
