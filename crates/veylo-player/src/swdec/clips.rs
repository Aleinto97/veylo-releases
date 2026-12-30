//! What the tests ask of every decoder of our own: small clips whose pictures are known (the
//! `clips/make.sh` of each), whole, after a jump, and damaged.

use std::sync::atomic::{AtomicU32, Ordering};

use super::reel::threads;
use crate::robust::Rng;
use crate::{demux, Demuxer, Packet, TrackKind, VideoDecoder, VideoFrame, VideoTrackInfo};

pub struct Clip {
    pub name: &'static str,
    pub data: &'static [u8],
    /// How many pictures it has.
    pub pictures: usize,
    /// The sum of them all by ffmpeg. (What becomes of chroma that has more samples than ours is our
    /// own affair: there is none for that.)
    pub sum: Option<u64>,
    /// How many times it is damaged.
    pub damaged: u64,
}
/// A clip that lies beside the tests, `clips/NAME.mkv`.
macro_rules! clip {
    ($name:literal, $pictures:literal, $sum:expr, $damaged:literal) => {
        $crate::swdec::clips::Clip {
            name: $name,
            data: include_bytes!(concat!("clips/", $name, ".mkv")),
            pictures: $pictures,
            sum: $sum,
            damaged: $damaged,
        }
    };
}
pub(super) use clip;

/// Opens a decoder with as many threads.
pub type Open = fn(&VideoTrackInfo, usize) -> Box<dyn VideoDecoder>;

pub fn open(clip: &Clip) -> (VideoTrackInfo, Vec<Packet>) {
    let file = std::io::Cursor::new(clip.data.to_vec());
    packets_of(demux::open_reader(Box::new(file)).expect("opens"))
}
pub fn packets_of(mut demuxer: Box<dyn Demuxer>) -> (VideoTrackInfo, Vec<Packet>) {
    let track = demuxer.info().video.clone().expect("a picture");
    let mut packets = Vec::new();
    while let Some(packet) = demuxer.next_packet().expect("reads") {
        if packet.kind == TrackKind::Video {
            packets.push(packet);
        }
    }
    (track, packets)
}
pub fn play(decoder: &mut dyn VideoDecoder, packets: &[Packet]) -> Vec<VideoFrame> {
    let mut frames = Vec::new();
    for packet in packets {
        frames.extend(decoder.decode(packet).expect("decodes"));
    }
    frames.extend(decoder.flush().expect("ends"));
    frames
}
/// The sum of pictures (FNV-1a).
pub fn sum<'a>(frames: impl IntoIterator<Item = &'a VideoFrame>) -> u64 {
    let mut sum = 0xcbf2_9ce4_8422_2325u64;
    for frame in frames {
        for byte in frame.y_plane.iter().chain(frame.uv_plane.iter()) {
            sum = (sum ^ u64::from(*byte)).wrapping_mul(0x100_0000_01b3);
        }
    }
    sum
}

/// Every picture is the right one: on as many threads as there are, on one, and on none at all; and
/// once more after a jump out of the middle.
pub fn whole(clips: &[Clip], make: Open) {
    for clip in clips {
        let name = clip.name;
        let (track, packets) = open(clip);
        let first = play(&mut *make(&track, 1), &packets);
        let right = clip.sum.unwrap_or_else(|| sum(&first));
        for threads in [threads(track.width, track.height), 1, 0] {
            let mut decoder = make(&track, threads);
            let frames = play(&mut *decoder, &packets);
            assert_eq!(frames.len(), clip.pictures, "{name}, {threads} threads");
            assert_eq!(sum(&frames), right, "{name}, {threads} threads");
            for packet in &packets[..packets.len() / 2] {
                decoder.decode(packet).unwrap();
            }
            decoder.reset().unwrap();
            let again = play(&mut *decoder, &packets);
            assert_eq!(sum(&again), right, "{name}, again");
        }
    }
}

/// Nothing is shown of a jump into the middle but what is right. (Of clips whose pictures come at
/// times that go up.)
pub fn jumps<'a>(clips: impl IntoIterator<Item = &'a Clip>, make: Open) {
    for clip in clips {
        let name = clip.name;
        let (track, packets) = open(clip);
        let mut decoder = make(&track, threads(track.width, track.height));
        let all = play(&mut *decoder, &packets);
        let times: Vec<f64> = all.iter().map(|f| f.pts_secs).collect();
        assert!(times.windows(2).all(|t| t[0] < t[1]), "{name}: {times:?}");
        let end = all.len() - 1;
        for floor in [1, 3.min(end), all.len() / 2, end] {
            decoder.reset().unwrap();
            decoder.set_seek_floor(Some(times[floor]));
            let after = play(&mut *decoder, &packets);
            assert_eq!(after.len(), all.len() - floor, "{name} from {floor}");
            assert_eq!(sum(&after), sum(&all[floor..]), "{name} from {floor}");
        }
        // Past the end the last picture stays.
        decoder.reset().unwrap();
        decoder.set_seek_floor(Some(1e6));
        let last = play(&mut *decoder, &packets);
        assert_eq!(sum(&last), sum(all.last()), "{name}");
        // Without a picture to begin with there is nothing, until another one comes.
        decoder.reset().unwrap();
        let rest = &packets[1..];
        let next = rest.iter().position(|packet| packet.is_keyframe);
        let next = next.unwrap_or(rest.len());
        assert!(play(&mut *decoder, &rest[..next]).is_empty(), "{name}");
    }
}

/// Whatever is damaged: no maker gives up a picture (`given_up` counts them), none waits for ever, and
/// there are no more pictures than there were, but for `more`. The first bytes of a packet are left
/// alone (`first`) where they are only the length of its first part.
/// `VEYLO_DAMAGE` says how many times as long this goes on as it does by itself.
pub fn damage(clips: &[Clip], make: Open, given_up: &AtomicU32, first: usize, more: usize) {
    let many: u64 = std::env::var("VEYLO_DAMAGE").map_or(1, |v| v.parse().expect("a number"));
    for clip in clips {
        let name = clip.name;
        let (track, packets) = open(clip);
        for seed in 1..=clip.damaged * many {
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
                        let byte = first + rng.below(data.len() - first);
                        data[byte] ^= 1 << rng.below(8);
                    }
                    4 => {
                        let byte = first + rng.below(data.len() - first);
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
            let mut decoder = make(&track, 1 + rng.below(3));
            let before = given_up.load(Ordering::Relaxed);
            let mut count = 0;
            for packet in &damaged {
                count += decoder.decode(packet).map_or(0, |frames| frames.len());
            }
            count += decoder.flush().map_or(0, |frames| frames.len());
            assert!(count <= packets.len() + more, "{name} {seed}: {count}");
            drop(decoder);
            assert_eq!(given_up.load(Ordering::Relaxed), before, "{name} {seed}");
        }
    }
}

/// How far the luma of a picture is from that of a still, all its samples together, as if they had
/// 8 bits.
pub fn far(frame: &VideoFrame, still: &[u16], stride: usize, depth: u32) -> u64 {
    // (Those with two bytes have their bits at the top.)
    let deep = frame.format == crate::PixelFormat::P010;
    let (up, step) = (16 - depth, 1 + usize::from(deep));
    let line = frame.y_plane.len() / frame.height as usize;
    let mut far = 0;
    for (line, own) in frame.y_plane.chunks(line).zip(still.chunks(stride)) {
        for (v, own) in line.chunks_exact(step).zip(own) {
            let v = match v {
                [low, high] => u16::from_le_bytes([*low, *high]) >> up,
                _ => u16::from(v[0]),
            };
            far += u64::from(v.abs_diff(*own) >> (depth - 8));
        }
    }
    far
}
