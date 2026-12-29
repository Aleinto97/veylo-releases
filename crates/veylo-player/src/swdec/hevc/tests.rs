//! Small clips whose pictures are known (`clips/make.sh`), whole and damaged.

use super::*;
use crate::robust::Rng;
use crate::{demux, TrackKind};

/// A clip, how many pictures it has, and the sum of them all by ffmpeg: every picture carries one of
/// its own as well, from whoever encoded it.
type Clip = (&'static str, &'static [u8], usize, Option<u64>);
const CLIPS: [Clip; 6] = [
    (
        "frames",
        include_bytes!("clips/frames.mkv"),
        14,
        Some(0xa073_9431_21e5_fe86),
    ),
    (
        "deep",
        include_bytes!("clips/deep.mkv"),
        12,
        Some(0xfdf6_0c77_c5f3_eff7),
    ),
    (
        "tiles",
        include_bytes!("clips/tiles.mkv"),
        9,
        Some(0xeb2f_4c96_5dc0_2b69),
    ),
    // (What becomes of chroma that has more samples than ours is our own affair.)
    ("half", include_bytes!("clips/half.mkv"), 8, None),
    ("full", include_bytes!("clips/full.mkv"), 8, None),
    ("grey", include_bytes!("clips/grey.mkv"), 6, None),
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
fn play(decoder: &mut HevcDecoder, packets: &[Packet]) -> Vec<VideoFrame> {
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
        // Each as the one who encoded it says.
        let mut decoder = HevcDecoder::new(&track).unwrap();
        decoder.compare_sums();
        let first = play(&mut decoder, &packets);
        assert_eq!(decoder.sums_compared(), [clip.2 as u32, 0], "{}", clip.0);
        let right = clip.3.unwrap_or_else(|| sum(&first));
        // On as many threads as there are, on one, and on none at all.
        for threads in [threads(track.width, track.height), 1, 0] {
            let mut decoder = HevcDecoder::with_threads(&track, threads).unwrap();
            let frames = play(&mut decoder, &packets);
            assert_eq!(frames.len(), clip.2, "{}, {threads} threads", clip.0);
            assert_eq!(sum(&frames), right, "{}, {threads} threads", clip.0);
            let times: Vec<f64> = frames.iter().map(|f| f.pts_secs).collect();
            if clip.0 != "tiles" {
                // (Those of that clip are not what its pictures' order says.)
                assert!(times.windows(2).all(|t| t[0] < t[1]), "{times:?}");
            }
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

/// Nothing is shown of a jump into the middle but what is right.
#[test]
fn a_jump_shows_what_the_whole_film_does() {
    for clip in CLIPS.iter().filter(|clip| clip.0 != "tiles") {
        let (track, packets) = open(clip);
        let mut decoder = HevcDecoder::new(&track).unwrap();
        let all = play(&mut decoder, &packets);
        for floor in [3, all.len() / 2, all.len() - 1] {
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

/// Whatever is damaged: no maker gives up a picture, none waits for ever, and there are no more
/// pictures than there were.
#[test]
fn damage_does_no_harm() {
    for (clip, seeds) in CLIPS.iter().zip([200u64, 200, 200, 100, 100, 50]) {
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
            let mut decoder = HevcDecoder::with_threads(&track, 1 + rng.below(3)).unwrap();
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
