//! Small clips whose pictures are known (`tools/do.sh clips`), whole and damaged.
//! (More of it is in the comparison with films of every encoder there was, by `examples/pictures.rs`.)

use super::header::Writer;
use super::*;
use crate::swdec::clips::{self, clip, open, play, sum, Clip};

/// (No two decoders round the transform alike. These are the sums of ours, which makes the same pictures
/// as ffmpeg to the last bit where it has the transform of that.)
const CLIPS: [Clip; 6] = [
    // Macroblocks of every kind, in packets, with weights of their own.
    clip!("plain", 9, Some(0x1719_c579_91a1_7bb1), 200),
    // Pictures of two fields, and quarters of a sample.
    clip!("fields", 9, Some(0x3a03_7de4_f6e5_2d55), 200),
    // Pictures that turned and grew, and some that only moved.
    clip!("warped", 9, Some(0x5687_732d_ac03_63e5), 200),
    clip!("even", 9, Some(0x876b_e99c_cf46_0751), 100),
    // Packets that say first what their macroblocks are. (No other decoder at hand has all of that.)
    clip!("apart", 6, Some(0xc21c_1069_9728_64fa), 200),
    // Something to look at, by Xvid; its size is no multiple of anything.
    clip!("film", 13, Some(0x8f95_8ba0_633c_c6dc), 60),
];
fn make(track: &VideoTrackInfo, threads: usize) -> Box<dyn VideoDecoder> {
    Box::new(Mpeg4Decoder::with_threads(track, threads).unwrap())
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
        let key = |packet: &Packet| key::key_picture(&track.extra_data, [0; 2], &packet.data);
        let ([wide, high], planes, _) = key(&packets[0]).expect("a key picture");
        assert_eq!([wide as u32, high as u32], [first.width, first.height]);
        // (Its last macroblocks are whole ones.)
        let stride = wide.next_multiple_of(16);
        assert_eq!(planes[0].len() % stride, 0, "{}", clip.name);
        assert_eq!(clips::far(first, &planes[0], stride, 8), 0, "{}", clip.name);
        assert!(key(&packets[1]).is_err(), "{}", clip.name);
    }
}

/// The header of a picture, and what follows it, by its bits (`_` is nothing).
fn picture(bits: &str) -> Vec<u8> {
    let bits: Vec<u8> = bits.bytes().filter(|bit| *bit != b'_').collect();
    let bytes = bits.chunks(8).map(|byte| {
        let byte = byte.iter().enumerate();
        byte.fold(0, |all, (i, bit)| all | (bit - b'0') << (7 - i))
    });
    [0, 0, 1, PICTURE].into_iter().chain(bytes).collect()
}
fn times(frames: &[VideoFrame]) -> Vec<f64> {
    frames.iter().map(|frame| frame.pts_secs).collect()
}

/// In an AVI a picture that is shown before the one it is made from comes together with that one, and an
/// empty one later; and packets have the times at which they come.
#[test]
fn two_pictures_may_come_in_one_packet() {
    let (track, packets) = open(&CLIPS[0]);
    let right = play(&mut *make(&track, 2), &packets);
    // (I0 P1 P4 B2 B3 I5 P7 B6 P8.)
    let empty = picture("01_0_1_00000_1_0_0_1111");
    let both = |a: usize, b: usize| [&packets[a].data[..], &packets[b].data[..]].concat();
    let one = |a: usize| packets[a].data.clone();
    let mut packed: Vec<Packet> = [
        one(0),
        one(1),
        both(2, 3),
        one(4),
        empty.clone(),
        one(5),
        both(6, 7),
        empty,
        one(8),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, data)| Packet {
        data,
        pts_secs: i as f64,
        ..packets[0].clone()
    })
    .collect();
    let frames = play(&mut *make(&track, 2), &packed);
    assert_eq!(sum(&frames), sum(&right));
    let all: Vec<f64> = (0..9).map(f64::from).collect();
    assert_eq!(times(&frames), all);
    // Without a picture there is nothing for its time: the next ones have theirs.
    packed[3].data.truncate(6);
    let frames = play(&mut *make(&track, 2), &packed);
    assert_eq!(times(&frames)[..], [0., 1., 2., 4., 5., 6., 7., 8.]);
}

/// A picture that nothing is told of is the last one again. It is shown once more only where others came
/// between.
#[test]
fn an_empty_picture_is_the_last_one_again() {
    let (track, packets) = open(&CLIPS[5]);
    let packet = |data: Vec<u8>, time: u8| Packet {
        data,
        pts_secs: time.into(),
        ..packets[0].clone()
    };
    let first = packet(packets[0].data.clone(), 0);
    let empty = packet(picture("01_0_1_00011_1_0_0_1111"), 3);
    let after = packet(packets[1].data.clone(), 4);
    // (Of these nothing is told either: nothing is of any macroblock of the one after them.)
    let between = |time: u8| {
        let bits = format!("10_0_1_{time:05b}_1_1_000_00100_001_001_0_11");
        packet(picture(&bits), time)
    };
    let film = |packets: &[&Packet]| {
        let packets: Vec<Packet> = packets.iter().map(|packet| (*packet).clone()).collect();
        play(&mut *make(&track, 2), &packets)
    };
    let right = film(&[&first, &after]);
    let frames = film(&[&first, &empty, &after]);
    assert_eq!(times(&frames), [0.0, 4.0]);
    assert_eq!(sum(&frames), sum(&right));
    let frames = film(&[&first, &empty, &between(1), &between(2), &after]);
    assert_eq!(times(&frames), [0.0, 1.0, 2.0, 3.0, 4.0]);
    for again in &frames[..4] {
        assert_eq!(sum([again]), sum(&right[..1]));
    }
    assert_eq!(sum(&frames[4..]), sum(&right[1..]));
}

/// Some streams never say what their pictures are like: the container knows how large they are.
#[test]
fn what_is_not_said_is_guessed() {
    let (track, mut packets) = open(&CLIPS[5]);
    let right = play(&mut *make(&track, 1), &packets);
    for packet in &mut packets {
        let units = split_annexb_nals(&packet.data);
        let left = units
            .iter()
            .filter(|unit| matches!(unit[0], PICTURE | 0xB2));
        let left = left.flat_map(|unit| [&[0, 0, 1], *unit].concat());
        packet.data = left.collect();
    }
    let track = VideoTrackInfo {
        extra_data: Vec::new(),
        ..track
    };
    let frames = play(&mut *make(&track, 1), &packets);
    assert_eq!(sum(&frames), sum(&right));
}

/// Who wrote a stream is known by what it says, and by that what is to be done otherwise.
#[test]
fn encoders_are_known_by_their_words() {
    let habits = |words: &[u8]| {
        let mut writer = Writer::default();
        writer.read(words);
        writer.habits()
    };
    let none = habits(b"something else");
    assert_eq!(none, habits(b""));
    assert_eq!(none, habits(b"XviD0050"));
    assert_eq!(none, habits(b"Lavc61.3.100"));
    assert!(!none.bare && !none.no_top && none.chroma == 0);
    assert!(habits(b"XviD0012").bare && habits(b"XviD0012").no_top);
    assert_eq!(habits(b"XviD0001\0\x7f").chroma, 1);
    assert_eq!(habits(b"DivX501b481p").chroma, 1);
    assert_eq!(habits(b"DivX503b1393p").chroma, 2);
    assert_eq!(habits(b"DivX503b1814p").chroma, 0);
    assert!(habits(b"DivX500Build413").early && !habits(b"DivX500Build414").early);
    assert!(habits(b"FFmpeg0.4.6b4600\0\x7f").bare);
    assert!(habits(b"FFmpeg v0.4.6 / libavcodec build: 4669").bare);
    assert!(!habits(b"FFmpeg0.4.8b4718").no_top);
    // Xvid may call itself DivX as well: that is for old players.
    let mut writer = Writer::default();
    writer.read(b"DivX999b000p");
    writer.read(b"XviD0050");
    assert_eq!(writer.habits(), none);
}
