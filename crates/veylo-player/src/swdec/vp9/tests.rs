//! Small clips whose pictures are known (`clips/make.sh`), whole and damaged.

use super::*;
use crate::robust::Rng;
use crate::{demux, TrackKind};

/// A clip, how many pictures it has, and the sum of them all by ffmpeg.
type Clip = (&'static str, &'static [u8], usize, Option<u64>);
const CLIPS: [Clip; 8] = [
    (
        "frames",
        include_bytes!("clips/frames.mkv"),
        16,
        Some(0x8962_1223_7372_0877),
    ),
    (
        "deep",
        include_bytes!("clips/deep.mkv"),
        12,
        Some(0x59c7_551a_13c3_1c91),
    ),
    (
        "tiles",
        include_bytes!("clips/tiles.mkv"),
        8,
        Some(0xb59c_a9c7_ce6b_0011),
    ),
    (
        "exact",
        include_bytes!("clips/exact.mkv"),
        4,
        Some(0x30cb_2f1e_4826_8414),
    ),
    // Some of its pictures are smaller than those they are made from.
    (
        "sizes",
        include_bytes!("clips/sizes.mkv"),
        20,
        Some(0x6935_9d8d_cc8a_c5e2),
    ),
    // (What becomes of chroma that has more samples than ours is our own affair.)
    ("half", include_bytes!("clips/half.mkv"), 8, None),
    ("tall", include_bytes!("clips/tall.mkv"), 8, None),
    ("full", include_bytes!("clips/full.mkv"), 8, None),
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
fn play(decoder: &mut Vp9Decoder, packets: &[Packet]) -> Vec<VideoFrame> {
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
        let first = play(&mut Vp9Decoder::new(&track).unwrap(), &packets);
        let right = clip.3.unwrap_or_else(|| sum(&first));
        // On as many threads as there are, on one, and on none at all.
        for threads in [threads(track.width, track.height), 1, 0] {
            let mut decoder = Vp9Decoder::with_threads(&track, threads).unwrap();
            let frames = play(&mut decoder, &packets);
            assert_eq!(frames.len(), clip.2, "{}, {threads} threads", clip.0);
            assert_eq!(sum(&frames), right, "{}, {threads} threads", clip.0);
            assert!(frames.windows(2).all(|t| t[0].pts_secs < t[1].pts_secs));
            // And once more, after a jump out of the middle.
            for packet in &packets[..packets.len() / 2] {
                decoder.decode(packet).unwrap();
            }
            decoder.reset().unwrap();
            let again = play(&mut decoder, &packets);
            assert_eq!(sum(&again), right, "{}, again", clip.0);
        }
    }
}

/// A key picture by itself is that of the film, but for the filter over its edges; no other picture
/// is made by itself.
#[test]
fn key_pictures_come_alone() {
    for clip in &CLIPS {
        let (track, packets) = open(clip);
        let first = &play(&mut Vp9Decoder::new(&track).unwrap(), &packets)[0];
        let (header, planes) = key::key_picture(&packets[0].data).expect("a key picture");
        assert_eq!((header.width, header.height), (first.width, first.height));
        let (wide, high) = (first.width as usize, first.height as usize);
        let half = [wide.div_ceil(2), high.div_ceil(2)];
        let sizes = planes.each_ref().map(Vec::len);
        let chroma = half[0] * half[1];
        assert_eq!(sizes, [wide * high, chroma, chroma], "{}", clip.0);
        // (Those with two bytes have their bits at the top.)
        let deep = first.format == crate::PixelFormat::P010;
        let up = 16 - u32::from(header.color.bit_depth);
        let (mut far, step) = (0u64, 1 + usize::from(deep));
        for (line, own) in first
            .y_plane
            .chunks(first.y_plane.len() / high)
            .zip(planes[0].chunks(wide))
        {
            for (v, own) in line.chunks_exact(step).zip(own) {
                let v = match v {
                    [low, high] => u16::from_le_bytes([*low, *high]) >> up,
                    _ => u16::from(v[0]),
                };
                far += u64::from(v.abs_diff(*own) >> (header.color.bit_depth - 8));
            }
        }
        assert!(far < 2 * (wide * high) as u64, "{}: {far} off", clip.0);
        assert!(key::key_picture(&packets[1].data).is_err(), "{}", clip.0);
    }
}

/// A picture is as large as it is, whatever those before it were.
#[test]
fn sizes_change() {
    let (track, packets) = open(&CLIPS[4]);
    let frames = play(&mut Vp9Decoder::new(&track).unwrap(), &packets);
    let sizes: Vec<(u32, u32)> = frames.iter().map(|f| (f.width, f.height)).collect();
    assert_eq!(sizes[..15], [(432, 244); 15]);
    assert_eq!(sizes[15..], [(324, 183); 5]);
}

/// Nothing is shown of a jump into the middle but what is right.
#[test]
fn a_jump_shows_what_the_whole_film_does() {
    for clip in &CLIPS {
        let (track, packets) = open(clip);
        let mut decoder = Vp9Decoder::new(&track).unwrap();
        let all = play(&mut decoder, &packets);
        for floor in [1, all.len() / 2, all.len() - 1] {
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
    for (clip, seeds) in CLIPS.iter().zip([200u64, 200, 100, 200, 20, 100, 100, 100]) {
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
                        let byte = rng.below(data.len());
                        data[byte] ^= 1 << rng.below(8);
                    }
                    4 => {
                        let byte = rng.below(data.len());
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
            let mut decoder = Vp9Decoder::with_threads(&track, 1 + rng.below(3)).unwrap();
            let mut count = 0;
            for packet in &damaged {
                count += decoder.decode(packet).map_or(0, |frames| frames.len());
            }
            count += decoder.flush().map_or(0, |frames| frames.len());
            assert!(count <= packets.len(), "{} {seed}: {count}", clip.0);
        }
    }
    assert_eq!(GIVEN_UP.load(Ordering::Relaxed), 0);
}
