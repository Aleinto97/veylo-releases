//! Small clips whose pictures are known (`clips/make.sh`), whole and damaged.

use super::*;
use crate::swdec::clips::{self, clip, open, play, Clip};

const CLIPS: [Clip; 8] = [
    clip!("frames", 16, Some(0x8962_1223_7372_0877), 200),
    clip!("deep", 12, Some(0x59c7_551a_13c3_1c91), 200),
    clip!("tiles", 8, Some(0xb59c_a9c7_ce6b_0011), 100),
    clip!("exact", 4, Some(0x30cb_2f1e_4826_8414), 200),
    // Some of its pictures are smaller than those they are made from.
    clip!("sizes", 20, Some(0x6935_9d8d_cc8a_c5e2), 20),
    clip!("half", 8, None, 100),
    clip!("tall", 8, None, 100),
    clip!("full", 8, None, 100),
];
fn make(track: &VideoTrackInfo, threads: usize) -> Box<dyn VideoDecoder> {
    Box::new(Vp9Decoder::with_threads(track, threads).unwrap())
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
        let (header, planes) = key::key_picture(&packets[0].data).expect("a key picture");
        assert_eq!((header.width, header.height), (first.width, first.height));
        let (wide, high) = (first.width as usize, first.height as usize);
        let sizes = planes.each_ref().map(Vec::len);
        let chroma = wide.div_ceil(2) * high.div_ceil(2);
        assert_eq!(sizes, [wide * high, chroma, chroma], "{}", clip.name);
        let far = clips::far(first, &planes[0], wide, header.color.bit_depth.into());
        assert!(far < 2 * (wide * high) as u64, "{}: {far} off", clip.name);
        assert!(key::key_picture(&packets[1].data).is_err(), "{}", clip.name);
    }
}

/// A picture is as large as it is, whatever those before it were.
#[test]
fn sizes_change() {
    let (track, packets) = open(&CLIPS[4]);
    let frames = play(&mut *make(&track, 1), &packets);
    let sizes: Vec<(u32, u32)> = frames.iter().map(|f| (f.width, f.height)).collect();
    assert_eq!(sizes[..15], [(432, 244); 15]);
    assert_eq!(sizes[15..], [(324, 183); 5]);
}
