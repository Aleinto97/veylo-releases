//! Small clips whose pictures are known (`clips/make.py`), whole and damaged.

use super::*;
use crate::robust::Rng;
use crate::{demux, TrackKind};

/// A clip, how many pictures it has, and the sum of them all by ffmpeg.
type Clip = (&'static str, &'static [u8], usize, u64);
/// Whole pictures; pairs of macroblocks; pictures of two fields among whole ones; 10 bits, in pairs.
const CLIPS: [Clip; 4] = [
    (
        "frames",
        include_bytes!("clips/frames.mkv"),
        14,
        0x93bd_b8c0_0bd9_b5f7,
    ),
    (
        "pairs",
        include_bytes!("clips/pairs.mkv"),
        12,
        0xb64f_231a_3374_2fd0,
    ),
    (
        "fields",
        include_bytes!("clips/fields.mkv"),
        14,
        0x812a_7f6e_7f73_56cc,
    ),
    (
        "deep",
        include_bytes!("clips/deep.mkv"),
        10,
        0x7465_eeac_a6f9_d50c,
    ),
];

fn open(clip: &Clip) -> (VideoTrackInfo, Vec<Packet>) {
    let file = std::io::Cursor::new(clip.1.to_vec());
    let mut demuxer = demux::open_reader(Box::new(file)).expect("opens");
    let track = demuxer.info().video.clone().expect("a picture");
    let mut packets = Vec::new();
    while let Some(packet) = demuxer.next_packet().expect("reads") {
        if packet.kind == TrackKind::Video {
            packets.push(packet);
        }
    }
    (track, packets)
}
fn play(decoder: &mut H264Decoder, packets: &[Packet]) -> Vec<VideoFrame> {
    let mut frames = Vec::new();
    for packet in packets {
        frames.extend(decoder.decode(packet).expect("decodes"));
    }
    frames.extend(decoder.flush().expect("ends"));
    frames
}
fn sum<'a>(frames: impl IntoIterator<Item = &'a VideoFrame>) -> u64 {
    let mut sum = 0xcbf2_9ce4_8422_2325u64;
    for frame in frames {
        for byte in frame.y_plane.iter().chain(frame.uv_plane.iter()) {
            sum = (sum ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
        }
    }
    sum
}

#[test]
fn every_picture_is_the_right_one() {
    for clip in &CLIPS {
        let (track, packets) = open(clip);
        // On as many threads as there are, on one, and on none at all.
        for threads in [threads(track.width, track.height), 1, 0] {
            let mut decoder = H264Decoder::with_threads(&track, threads).unwrap();
            let frames = play(&mut decoder, &packets);
            assert_eq!(frames.len(), clip.2, "{}, {threads} threads", clip.0);
            assert_eq!(sum(&frames), clip.3, "{}, {threads} threads", clip.0);
            let times: Vec<f64> = frames.iter().map(|f| f.pts_secs).collect();
            if clip.0 != "fields" {
                // (Those of that clip are not what its pictures' order says.)
                assert!(times.windows(2).all(|t| t[0] < t[1]), "{times:?}");
            }
            // And once more, after a jump out of the middle.
            for packet in &packets[..packets.len() / 2] {
                decoder.decode(packet).unwrap();
            }
            decoder.reset().unwrap();
            let again = play(&mut decoder, &packets);
            assert_eq!(sum(&again), clip.3, "{}, again", clip.0);
        }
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

/// Nothing is shown of a jump into the middle but what is right.
#[test]
fn a_jump_shows_what_the_whole_film_does() {
    for clip in &CLIPS[..2] {
        let (track, packets) = open(clip);
        let mut decoder = H264Decoder::new(&track).unwrap();
        let all = play(&mut decoder, &packets);
        for floor in [3, 7, all.len() - 1] {
            let target = all[floor].pts_secs;
            decoder.reset().unwrap();
            decoder.set_seek_floor(Some(target));
            let after = play(&mut decoder, &packets);
            assert_eq!(after.len(), all.len() - floor, "{} from {floor}", clip.0);
            assert_eq!(sum(&after), sum(&all[floor..]), "{} from {floor}", clip.0);
        }
        // Past the end the last picture stays.
        decoder.reset().unwrap();
        decoder.set_seek_floor(Some(1e6));
        let last = play(&mut decoder, &packets);
        assert_eq!(sum(&last), sum(all.last()), "{}", clip.0);
        // Without a picture to begin with there is nothing.
        decoder.reset().unwrap();
        assert!(play(&mut decoder, &packets[1..]).is_empty());
    }
}

/// Whatever is damaged: no maker gives up a picture, none waits for ever, and there are no more
/// pictures than there were.
#[test]
fn damage_does_no_harm() {
    for (clip, seeds) in CLIPS.iter().zip([150u64, 150, 150, 100]) {
        let (track, packets) = open(clip);
        for seed in 1..=seeds {
            let mut rng = Rng(seed * 0x9E37_79B9 + 7);
            let mut damaged = packets.clone();
            for _ in 0..1 + rng.below(6) {
                let at = rng.below(damaged.len());
                let data = &mut damaged[at].data;
                if data.len() < 8 {
                    continue;
                }
                match rng.below(8) {
                    0..=3 => {
                        // (Not the length of the part: it would only be another one.)
                        let byte = 4 + rng.below(data.len() - 4);
                        data[byte] ^= 1 << rng.below(8);
                    }
                    4 => {
                        let byte = 4 + rng.below(data.len() - 4);
                        data[byte] = rng.next() as u8;
                    }
                    5 => data.truncate(rng.below(data.len())),
                    6 => {
                        damaged.remove(at);
                    }
                    _ => {
                        let other = rng.below(damaged.len());
                        damaged.swap(at, other);
                    }
                }
                if damaged.is_empty() {
                    break;
                }
            }
            let mut decoder = H264Decoder::with_threads(&track, 1 + rng.below(3)).unwrap();
            let mut count = 0;
            for packet in &damaged {
                count += decoder.decode(packet).map_or(0, |frames| frames.len());
            }
            count += decoder.flush().map_or(0, |frames| frames.len());
            assert!(count <= packets.len() + 1, "{} {seed}: {count}", clip.0);
        }
    }
    assert_eq!(GIVEN_UP.load(Ordering::Relaxed), 0);
}
