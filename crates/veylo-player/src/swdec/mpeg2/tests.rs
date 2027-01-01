//! Small clips whose pictures are known (`tools/do.sh clips`), whole and damaged.
//! (More of it is in the comparison with every public stream, by `examples/pictures.rs`.)

use super::*;
use crate::swdec::clips::{self, clip, open, play, sum, Clip};

/// (No two decoders round the transform alike. These are the sums of ours, which makes the same pictures
/// as ffmpeg to the last bit where it has the transform of that.)
const CLIPS: [Clip; 6] = [
    // Whole frames, with macroblocks of every kind.
    clip!("frames", 9, Some(0x8470_61ae_6634_d078), 200),
    // Pictures that are fields among them, either one first.
    clip!("fields", 11, Some(0x353a_df8b_499a_db7c), 200),
    // The same with more chroma.
    clip!("half", 11, Some(0xef0d_ddd2_8853_0a7f), 100),
    clip!("full", 11, Some(0x7ad0_4973_9b96_b4de), 100),
    // Something to look at, of two fields to a frame; and MPEG-1.
    clip!("film", 11, Some(0xf651_0fde_ec2c_d09f), 60),
    clip!("old", 11, Some(0xbb77_5889_9fcd_efb8), 60),
];
fn make(track: &VideoTrackInfo, threads: usize) -> Box<dyn VideoDecoder> {
    Box::new(Mpeg2Decoder::with_threads(track, threads).unwrap())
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
    clips::damage(&CLIPS, make, &GIVEN_UP, 4, 1);
}

/// A key picture by itself is that of the film; no other picture is made by itself.
#[test]
fn key_pictures_come_alone() {
    for clip in &CLIPS {
        let (track, packets) = open(clip);
        let first = &play(&mut *make(&track, 1), &packets)[0];
        let ([wide, high], planes, _) =
            key::key_picture(&track.extra_data, &packets[0].data).expect("a key picture");
        assert_eq!([wide as u32, high as u32], [first.width, first.height]);
        // (Its last macroblocks are whole ones.)
        let stride = wide.next_multiple_of(16);
        assert_eq!(planes[0].len() % stride, 0, "{}", clip.name);
        assert_eq!(clips::far(first, &planes[0], stride, 8), 0, "{}", clip.name);
        let after = key::key_picture(&track.extra_data, &packets[1].data);
        assert!(after.is_err(), "{}", clip.name);
    }
}

/// The first pictures of a group are made from one before it as well: after a jump they are left out, and
/// where the group says that this one was cut away.
#[test]
fn a_group_may_need_what_was_before_it() {
    let (track, mut packets) = open(&CLIPS[1]);
    let all = play(&mut *make(&track, 2), &packets);
    let second = packets.iter().rposition(|p| p.is_keyframe).unwrap();
    assert!(second > 0);
    let after = play(&mut *make(&track, 2), &packets[second..]);
    // (Two come between the pictures before it and its own first one.)
    let first = second + 2;
    assert_eq!(sum(&after), sum(&all[first..]));
    let data = &mut packets[second].data;
    let group = data.windows(4).position(|w| w == [0, 0, 1, GROUP]).unwrap();
    data[group + 7] |= 0x20;
    let cut = play(&mut *make(&track, 2), &packets);
    assert_eq!(cut.len(), all.len() - 2);
    assert_eq!(sum(&cut), sum(all[..second].iter().chain(&all[first..])));
}

/// The other field of a frame is missing: the one there is shows for both.
#[test]
fn a_field_alone_is_a_picture() {
    let (track, packets) = open(&CLIPS[1]);
    let mut packet = packets[0].clone();
    let starts = packet.data.windows(4).enumerate();
    let pictures: Vec<usize> = starts
        .filter(|(_, w)| *w == [0, 0, 1, PICTURE])
        .map(|(at, _)| at)
        .collect();
    assert_eq!(pictures.len(), 2);
    packet.data.truncate(pictures[1]);
    // (And the same field once more is not the other one: a key picture is made of the first alone.)
    for more in [&packet.data[..], &packets[0].data] {
        let both = [&packet.data[..], more].concat();
        let ([wide, _], planes, _) = key::key_picture(&track.extra_data, &both).unwrap();
        let wide = wide.next_multiple_of(16);
        assert!(planes[0]
            .chunks(2 * wide)
            .all(|two| two[..wide] == two[wide..]));
    }
    let frames = play(&mut *make(&track, 1), &[packet]);
    let whole = play(&mut *make(&track, 1), &packets[..1]);
    let ([alone], [whole]) = (&frames[..], &whole[..]) else {
        panic!("{} and {} pictures", frames.len(), whole.len());
    };
    let wide = alone.width as usize;
    let lines = |frame: &VideoFrame, first: usize| -> Vec<Vec<u8>> {
        let lines = frame.y_plane.chunks(wide).skip(first).step_by(2);
        lines.map(<[u8]>::to_vec).collect()
    };
    assert_eq!(lines(alone, 0), lines(alone, 1));
    assert_eq!(lines(alone, 0), lines(whole, 0));
    assert_ne!(lines(alone, 1), lines(whole, 1));
}

/// A picture of nothing but the means of its blocks, as MPEG-1 has them for a quick look.
#[test]
fn a_rough_picture_is_one() {
    let mut bits = String::new();
    // A sequence of 16 x 16, a picture of kind 4, and its only macroblock: 40 more than grey.
    for (n, v) in [
        (32, 0x1B3),
        (12, 16),
        (12, 16),
        (4, 1),
        (4, 3),
        (18, 9),
        (1, 1),
        (10, 9),
        (3, 0),
    ] {
        bits += &format!("{v:0n$b}");
    }
    for (n, v) in [(32, 0x100), (10, 0), (3, 4), (16, 0), (1, 0), (2, 0)] {
        bits += &format!("{v:0n$b}");
    }
    bits += &format!("{:032b}{:05b}0", 0x101, 1);
    bits += concat!("1", "1", "11110", "101000", "100", "100", "100", "00", "00", "1");
    let data = bits.as_bytes().chunks(8).map(|byte| {
        let byte = byte.iter().enumerate();
        byte.fold(0, |all, (i, bit)| all | (bit - b'0') << (7 - i))
    });
    let (track, packets) = open(&CLIPS[5]);
    let packet = Packet {
        data: data.collect(),
        ..packets[0].clone()
    };
    let track = VideoTrackInfo {
        extra_data: Vec::new(),
        ..track
    };
    let frames = play(&mut *make(&track, 1), &[packet]);
    assert_eq!(frames.len(), 1);
    assert_eq!((frames[0].width, frames[0].height), (16, 16));
    assert!(frames[0].y_plane.iter().all(|v| *v == 168));
    assert!(frames[0].uv_plane.iter().all(|v| *v == 128));
}
