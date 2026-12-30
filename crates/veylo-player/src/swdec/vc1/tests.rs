//! Small clips whose pictures are known, whole and damaged. They are drawn by lot (`lot.rs`), so that all the
//! standard has comes in a few of them; ffmpeg makes the same pictures of each to the last bit.
//! (More of it is in the comparison with the films there are, by `examples/pictures.rs`.)

use super::*;
use crate::swdec::clips::{self, clip, open, play, sum, Clip};

const CLIPS: [Clip; 7] = [
    // Whole frames, with a quantiser for every macroblock.
    clip!("frames", 10, Some(0xd7f2_071f_231c_e797), 200),
    // In slices, whose blocks go over into each other.
    clip!("slices", 10, Some(0x59fd_ada3_e5ea_96c2), 200),
    // Two fields woven into one picture, and motions that go far.
    clip!("woven", 10, Some(0x3c41_61c7_b0e6_86b8), 200),
    // One field after the other.
    clip!("fields", 11, Some(0x22c4_7a0f_304c_940f), 200),
    // Of every kind in turn.
    clip!("mixed", 15, Some(0x15b1_ceed_4ead_6717), 200),
    // Windows Media Video 9: the main profile, of a size that is no multiple of anything.
    clip!("main", 10, Some(0x5f77_7434_6286_119a), 200),
    clip!("lapped", 10, Some(0x9962_27eb_cd7b_8b50), 100),
];
const FRAMES: &Clip = &CLIPS[0];
const MAIN: &Clip = &CLIPS[5];
fn make(track: &VideoTrackInfo, threads: usize) -> Box<dyn VideoDecoder> {
    Box::new(Vc1Decoder::with_threads(track, threads).unwrap())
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
    clips::damage(&CLIPS, make, &GIVEN_UP, 0, 1);
}

/// A key picture by itself is that of the film; no other picture is made by itself.
#[test]
fn key_pictures_come_alone() {
    for clip in &CLIPS {
        let (track, packets) = open(clip);
        let first = &play(&mut *make(&track, 1), &packets)[0];
        let size = [track.width as usize, track.height as usize];
        let key =
            |packet: &Packet| key::key_picture(&track.codec, &track.extra_data, size, &packet.data);
        let ([wide, high], planes, _) = key(&packets[0]).expect("a key picture");
        assert_eq!([wide as u32, high as u32], [first.width, first.height]);
        let stride = wide.next_multiple_of(16);
        assert_eq!(planes[0].len() % stride, 0, "{}", clip.name);
        assert_eq!(clips::far(first, &planes[0], stride, 8), 0, "{}", clip.name);
        assert!(key(&packets[2]).is_err(), "{}", clip.name);
        // And so it is made for the frames to seek by.
        let mut stills = crate::stills::KeyPictures::new(&track).expect("a decoder for them");
        let still = stills.decode(&packets[0].data).expect("a key picture");
        assert_eq!(still.crop[2..], [wide, high], "{}", clip.name);
        let far = clips::far(first, &still.planes[0], still.stride[0], 8);
        assert_eq!(far, 0, "{}", clip.name);
        let small = stills.small(&packets[0].data, 88).expect("a small one");
        assert!((60..=120).contains(&small.width), "{}", small.width);
    }
}

/// Bits as they are written (`_` is nothing), and what ends them.
fn unit(code: u8, bits: &str) -> Vec<u8> {
    let bits = bits.bytes().filter(|bit| *bit != b'_').chain(*b"1");
    let bits: Vec<u8> = bits.map(|bit| bit - b'0').collect();
    let bytes = bits.chunks(8).map(|byte| {
        let byte = byte.iter().enumerate();
        byte.fold(0, |all, (i, bit)| all | bit << (7 - i))
    });
    [0, 0, 1, code].into_iter().chain(bytes).collect()
}
/// A clip whose headers are only where the container has them.
fn bare(clip: &Clip) -> (VideoTrackInfo, Vec<Packet>) {
    let (track, mut packets) = open(clip);
    for packet in &mut packets {
        let left = units(&packet.data, false).into_iter();
        let left = left.filter(|unit| ![header::SEQUENCE, header::ENTRY].contains(&unit[0]));
        packet.data = left.flat_map(|unit| [&[0, 0, 1], unit].concat()).collect();
    }
    (track, packets)
}

/// Some files leave out the start code of a frame, for a packet has one and no more.
#[test]
fn a_packet_without_a_start_code_is_a_frame() {
    let (track, mut packets) = bare(FRAMES);
    let right = play(&mut *make(&track, 2), &packets);
    assert_eq!(Some(sum(&right)), FRAMES.sum);
    for packet in &mut packets {
        assert_eq!(packet.data[..4], [0, 0, 1, FRAME]);
        packet.data.drain(..4);
    }
    let frames = play(&mut *make(&track, 2), &packets);
    assert_eq!(sum(&frames), sum(&right));
}

/// Pictures may be made in a smaller range than they are shown in: then only what is shown is another one.
#[test]
fn levels_are_brought_back_when_they_are_shown() {
    let (mut track, packets) = bare(FRAMES);
    let plain = play(&mut *make(&track, 2), &packets);
    let sequence = units(&track.extra_data, false)[0].to_vec();
    // (No size of its own; luma is stretched by twelve eighths, chroma stays as it is.)
    let entry = unit(header::ENTRY, "01_0_0_1_0_0_01_1_0_00_0_1_011_0");
    track.extra_data = [&[0, 0, 1], &sequence[..], &entry[..]].concat();
    let frames = play(&mut *make(&track, 2), &packets);
    assert_eq!(frames.len(), plain.len());
    for (frame, plain) in frames.iter().zip(&plain) {
        let wider = plain.y_plane.iter().map(|v| {
            let v = (((i32::from(*v) - 128) * 12 + 4) >> 3) + 128;
            v.clamp(0, 255) as u8
        });
        assert!(wider.eq(frame.y_plane.iter().copied()));
        assert!(plain.uv_plane == frame.uv_plane);
    }
}

/// What does not belong to a picture does it no harm: a header of others between its fields, or a slice where
/// nothing is told of it.
#[test]
fn what_is_not_its_own_does_a_picture_no_harm() {
    let before = GIVEN_UP.load(Ordering::Relaxed);
    for clip in &CLIPS[2..5] {
        let (track, packets) = bare(clip);
        // (The header there is, but with a size of its own behind its first 13 bits: 2048 x 144.)
        let entry = units(&track.extra_data, false)[1];
        let bits: String = entry[1..].iter().map(|v| format!("{v:08b}")).collect();
        let wide = format!(
            "{}_1_001111111111_000001000111_{}",
            &bits[..13],
            &bits[14..17]
        );
        let other = unit(header::ENTRY, &wide);
        let empty = unit(FRAME, "10_1111");
        let slice = unit(SLICE, "000000000_0_0110_1010_0110_1010");
        let mut coming = Coming::new(&track.codec, [0; 2], &track.extra_data).unwrap();
        let again = coming.frames(&[&empty[..], &slice].concat());
        assert_eq!(again[0].parts[0].picture.kind, Kind::Same);
        assert!(again[0].parts[0].slices.is_empty());
        let mut odd = Vec::new();
        for packet in &packets {
            let parts = units(&packet.data, false);
            let parts: Vec<_> = (parts.iter())
                .map(|part| [&[0, 0, 1], *part].concat())
                .collect();
            let own = [&parts.join(&other[..]), &[0, 0, 1][..], entry].concat();
            for data in [own, [&empty[..], &slice].concat()] {
                odd.push(Packet {
                    data,
                    ..packet.clone()
                });
            }
        }
        let frames = play(&mut *make(&track, 2), &odd);
        assert!(frames.len() > packets.len(), "{}", clip.name);
    }
    assert_eq!(GIVEN_UP.load(Ordering::Relaxed), before);
}

/// A picture of which nothing is told is the last one again.
#[test]
fn an_empty_picture_is_the_last_one_again() {
    let empty = |clip: &Clip| match clip.name {
        "main" => vec![],
        _ => unit(FRAME, "1111"),
    };
    for clip in [FRAMES, MAIN] {
        let (track, packets) = open(clip);
        let film = |some: &[(&[u8], f64)]| {
            let packets: Vec<Packet> = some
                .iter()
                .map(|(data, time)| Packet {
                    data: data.to_vec(),
                    pts_secs: *time,
                    ..packets[0].clone()
                })
                .collect();
            play(&mut *make(&track, 2), &packets)
        };
        let (first, after) = (&packets[0].data[..], &packets[1].data[..]);
        let right = film(&[(first, 0.0), (after, 1.0)]);
        let frames = film(&[(first, 0.0), (&empty(clip), 1.0), (after, 2.0)]);
        let times: Vec<f64> = frames.iter().map(|frame| frame.pts_secs).collect();
        assert_eq!(times, [0.0, 1.0, 2.0], "{}", clip.name);
        let same = [&right[0], &right[0], &right[1]];
        // (What is in the middle is rounded the other way after it in the main profile.)
        let many = if clip.name == "main" { 2 } else { 3 };
        assert_eq!(sum(&frames[..many]), sum(same.into_iter().take(many)));
    }
}

/// Windows Media Video 9 is older than the standard: what was made before that is another format.
#[test]
fn what_is_older_than_the_standard_is_refused() {
    let (track, _) = open(MAIN);
    assert_eq!(track.codec, VideoCodec::Unknown("wmv3".into()));
    let opens = |with: &dyn Fn(&mut Vec<u8>)| {
        let mut track = track.clone();
        with(&mut track.extra_data);
        Vc1Decoder::new(&track).is_ok()
    };
    assert!(opens(&|_| {}));
    assert!(!opens(&|bytes| bytes[3] &= !1));
    assert!(!opens(&|bytes| bytes[0] |= 0xC0));
    assert!(!opens(&|bytes| bytes.truncate(3)));
}

/// Whether there are two fields is known before the first picture.
#[test]
fn fields_are_known_by_the_headers() {
    for clip in &CLIPS {
        let (track, _) = open(clip);
        let fields = match clip.name {
            "main" | "lapped" => None,
            "frames" | "slices" => Some(false),
            _ => Some(true),
        };
        assert_eq!(has_fields(&track.extra_data), fields, "{}", clip.name);
    }
}
