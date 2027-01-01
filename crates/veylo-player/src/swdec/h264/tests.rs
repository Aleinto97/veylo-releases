//! Small clips whose pictures are known (`tools/do.sh clips`), whole and damaged.

use super::*;
use crate::swdec::clips::{self, clip, open, play, Clip};

const CLIPS: [Clip; 12] = [
    clip!("frames", 14, Some(0x93bd_b8c0_0bd9_b5f7), 150),
    // Pairs of macroblocks.
    clip!("pairs", 12, Some(0xb64f_231a_3374_2fd0), 150),
    // Pictures of two fields among whole ones.
    clip!("fields", 14, Some(0x812a_7f6e_7f73_56cc), 150),
    // 10 bits, in pairs.
    clip!("deep", 10, Some(0x7465_eeac_a6f9_d50c), 100),
    // More chroma than films have: twice as much, in 10 bits and in pairs, and as much as luma.
    clip!("wide", 8, Some(0xb680_dfc0_c3df_7e95), 100),
    clip!("full", 8, Some(0x95f3_c4a4_1192_bef6), 100),
    // Without a transform, nothing is lost.
    clip!("plain", 3, Some(0xb62f_32b6_d321_7dd9), 60),
    // Three planes that know nothing of each other.
    clip!("apart", 6, Some(0x23f3_b3be_9d89_677f), 80),
    // Macroblocks dealt out to four groups, and to two in fields whose coefficients come in parts of their own.
    clip!("groups", 11, Some(0x93a0_4d84_3f2b_afc5), 150),
    clip!("parts", 7, Some(0xb762_64c2_da28_1c13), 150),
    // Slices another stream can take over from, and such that take over; and one that does so from itself alone
    // (whose sum is by ourselves: nobody else has it right).
    clip!("switch", 8, Some(0x72a9_d521_701d_516b), 100),
    clip!("still", 2, Some(0x4c0f_ae68_7a62_ba97), 60),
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
    // (The times of the one are not what its pictures' order says; the other's second picture needs no first one.)
    let others = |clip: &&Clip| !["fields", "still"].contains(&clip.name);
    clips::jumps(CLIPS.iter().filter(others), make);
}
#[test]
fn damage_does_no_harm() {
    clips::damage(&CLIPS, make, &GIVEN_UP, 4, 1);
}

/// What a part of a slice says that was lost is done without: the picture is there, less sharp.
#[test]
fn a_lost_part_of_a_slice_costs_no_picture() {
    use crate::bitstream::h264::{NAL_SLICE_DPB, NAL_SLICE_DPC};
    let clip = CLIPS.iter().find(|clip| clip.name == "parts").unwrap();
    let (track, packets) = open(clip);
    let whole = play(&mut H264Decoder::new(&track).unwrap(), &packets);
    for lost in [NAL_SLICE_DPB, NAL_SLICE_DPC] {
        let mut left = packets.clone();
        for packet in &mut left {
            let units = packet_nals(&packet.data, 0).unwrap();
            let kept = units.into_iter().filter(|unit| unit[0] & 31 != lost);
            packet.data = kept
                .flat_map(|unit| [&[0, 0, 0, 1], unit].concat())
                .collect();
        }
        assert!(left
            .iter()
            .zip(&packets)
            .any(|(a, b)| a.data.len() < b.data.len()));
        let frames = play(&mut H264Decoder::new(&track).unwrap(), &left);
        assert_eq!(frames.len(), whole.len());
        let off: u32 = frames
            .iter()
            .zip(&whole)
            .flat_map(|(a, b)| a.y_plane.iter().zip(&b.y_plane))
            .map(|(a, b)| u32::from(a.abs_diff(*b)))
            .sum();
        let samples = 64 * 64 * whole.len() as u32;
        assert!(off > 0 && off < samples * 48, "{lost}: {off} in {samples}");
    }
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
