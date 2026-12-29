//! Small clips whose pictures are known (`clips/make.sh`), whole and damaged.

use super::*;
use crate::robust::Rng;
use crate::swdec::clips::{self, clip, open, play, sum, Clip};

const CLIPS: [Clip; 6] = [
    clip!("frames", 14, Some(0xa073_9431_21e5_fe86), 200),
    clip!("deep", 12, Some(0xfdf6_0c77_c5f3_eff7), 200),
    clip!("tiles", 9, Some(0xeb2f_4c96_5dc0_2b69), 200),
    clip!("half", 8, None, 100),
    clip!("full", 8, None, 100),
    clip!("grey", 6, None, 50),
];
fn make(track: &VideoTrackInfo, threads: usize) -> Box<dyn VideoDecoder> {
    Box::new(HevcDecoder::with_threads(track, threads).unwrap())
}

#[test]
fn every_picture_is_the_right_one() {
    // Each as the one who encoded it says: every picture carries a sum of its own.
    for clip in &CLIPS {
        let (track, packets) = open(clip);
        let mut decoder = HevcDecoder::new(&track).unwrap();
        decoder.compare_sums();
        play(&mut decoder, &packets);
        let compared = decoder.sums_compared();
        assert_eq!(compared, [clip.pictures as u32, 0], "{}", clip.name);
    }
    clips::whole(&CLIPS, make);
}
#[test]
fn a_jump_shows_what_the_whole_film_does() {
    // (The times of that clip are not what its pictures' order says.)
    clips::jumps(CLIPS.iter().filter(|clip| clip.name != "tiles"), make);
}
#[test]
fn damage_does_no_harm() {
    clips::damage(&CLIPS, make, &GIVEN_UP, 4, 1);
}

/// A camera leaves a picture behind in the packet of the next one: it is not shown, unless
/// something says that another one begins.
#[test]
fn a_stray_picture_in_a_packet_is_passed_by() {
    let (track, mut packets) = open(&CLIPS[0]);
    let right = play(&mut HevcDecoder::new(&track).unwrap(), &packets);
    let whole = packets.clone();
    let stray = packets[1].data.clone();
    packets[0].data.extend(&stray);
    let frames = play(&mut HevcDecoder::new(&track).unwrap(), &packets);
    assert_eq!((frames.len(), sum(&frames)), (right.len(), sum(&right)));
    // (An access unit delimiter.)
    let mut both = whole;
    let second = both.remove(1).data;
    both[0].data.extend([0, 0, 0, 3, 0x46, 0x01, 0x50]);
    both[0].data.extend(second);
    let frames = play(&mut HevcDecoder::new(&track).unwrap(), &both);
    assert_eq!((frames.len(), sum(&frames)), (right.len(), sum(&right)));
}

/// The same with what the container says of the stream.
#[test]
fn damaged_parameter_sets_do_no_harm() {
    for clip in &CLIPS {
        let (track, packets) = open(clip);
        for seed in 1..=150u64 {
            let mut rng = Rng(seed * 0x9E37_79B9 + 11);
            let mut track = track.clone();
            for _ in 0..1 + rng.below(3) {
                let at = rng.below(track.extra_data.len());
                track.extra_data[at] ^= 1 << rng.below(8);
            }
            let Ok(mut decoder) = HevcDecoder::with_threads(&track, 2) else {
                continue;
            };
            for packet in &packets {
                let _ = decoder.decode(packet);
            }
            let _ = decoder.flush();
        }
    }
    assert_eq!(GIVEN_UP.load(Ordering::Relaxed), 0);
}
