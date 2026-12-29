//! Small clips whose pictures are known (`clips/make.sh`), whole and damaged; and films that are named
//! from outside (`VEYLO_AV1`), of which none is kept here.

use super::making::GIVEN_UP;
use super::told::{self, Others, Told};
use super::*;
use crate::robust::Rng;
use crate::swdec::bands::Sample;
use crate::{demux, Demuxer, TrackKind};

/// A clip, how many pictures it has, and the sum of them all by ffmpeg.
type Clip = (&'static str, &'static [u8], usize, Option<u64>);
const CLIPS: [Clip; 10] = [
    (
        "frames",
        include_bytes!("clips/frames.mkv"),
        14,
        Some(0x87ed_5123_b436_1cf9),
    ),
    // With film grain, and matrices that make some frequencies coarser.
    (
        "deep",
        include_bytes!("clips/deep.mkv"),
        10,
        Some(0x4c71_28d1_681f_7899),
    ),
    // Segments, too, and quantisers and filters that change from block to block.
    (
        "tiles",
        include_bytes!("clips/tiles.mkv"),
        6,
        Some(0xaa0e_f871_c3bb_e301),
    ),
    (
        "exact",
        include_bytes!("clips/exact.mkv"),
        3,
        Some(0xa29e_d03b_fd68_f1aa),
    ),
    // Motions of the whole picture that lead far out of it.
    (
        "shaken",
        include_bytes!("clips/shaken.mkv"),
        16,
        Some(0x90d6_4d1a_1b46_aed1),
    ),
    // Made less wide than it is shown, and some smaller than those they are made from.
    (
        "narrow",
        include_bytes!("clips/narrow.mkv"),
        8,
        Some(0xe74b_f7d9_e826_7c1d),
    ),
    // Few colours, and blocks copied from elsewhere in their picture.
    (
        "screen",
        include_bytes!("clips/screen.mkv"),
        6,
        Some(0x3c91_a143_81b0_2ee9),
    ),
    // (What becomes of chroma that has more samples than ours is our own affair.)
    ("half", include_bytes!("clips/half.mkv"), 6, None),
    ("full", include_bytes!("clips/full.mkv"), 6, None),
    ("grey", include_bytes!("clips/grey.mkv"), 6, None),
];

fn open(clip: &Clip) -> (VideoTrackInfo, Vec<Packet>) {
    let file = std::io::Cursor::new(clip.1.to_vec());
    packets_of(demux::open_reader(Box::new(file)).expect("opens"))
}
fn packets_of(mut demuxer: Box<dyn Demuxer>) -> (VideoTrackInfo, Vec<Packet>) {
    let track = demuxer.info().video.clone().expect("a picture");
    let mut packets = Vec::new();
    while let Ok(Some(packet)) = demuxer.next_packet() {
        if packet.kind == TrackKind::Video {
            packets.push(packet);
        }
    }
    (track, packets)
}
fn play(decoder: &mut Av1Decoder, packets: &[Packet]) -> Vec<VideoFrame> {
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
        let first = play(&mut Av1Decoder::new(&track).unwrap(), &packets);
        let right = clip.3.unwrap_or_else(|| sum(&first));
        // On as many threads as there are, on one, and on none at all.
        for threads in [threads(track.width, track.height), 1, 0] {
            let mut decoder = Av1Decoder::with_threads(&track, threads).unwrap();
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

/// Nothing is shown of a jump into the middle but what is right.
#[test]
fn a_jump_shows_what_the_whole_film_does() {
    for clip in &CLIPS {
        let (track, packets) = open(clip);
        let mut decoder = Av1Decoder::new(&track).unwrap();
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
        // Without a picture to begin with there is nothing, until another one comes.
        decoder.reset().unwrap();
        let rest = &packets[1..];
        let next = rest.iter().position(|packet| packet.is_keyframe);
        let next = next.unwrap_or(rest.len());
        assert!(play(&mut decoder, &rest[..next]).is_empty(), "{}", clip.0);
    }
}

/// Whatever is damaged: no maker gives up a picture, none waits for ever, and there are no more
/// pictures than there were.
#[test]
fn damage_does_no_harm() {
    let many: u64 = std::env::var("VEYLO_DAMAGE").map_or(1, |v| v.parse().expect("a number"));
    // (More of the small ones.)
    let seeds = [100u64, 100, 30, 100, 12, 50, 80, 80, 80, 100];
    assert_eq!(seeds.len(), CLIPS.len());
    for (clip, seeds) in CLIPS.iter().zip(seeds) {
        let (track, packets) = open(clip);
        for seed in 1..=seeds * many {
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
            let mut decoder = Av1Decoder::with_threads(&track, 1 + rng.below(3)).unwrap();
            let before = GIVEN_UP.load(Ordering::Relaxed);
            let mut count = 0;
            for packet in &damaged {
                count += decoder.decode(packet).map_or(0, |frames| frames.len());
            }
            count += decoder.flush().map_or(0, |frames| frames.len());
            assert!(count <= packets.len(), "{} {seed}: {count}", clip.0);
            drop(decoder);
            assert_eq!(
                GIVEN_UP.load(Ordering::Relaxed),
                before,
                "{} {seed}",
                clip.0
            );
        }
    }
}

/// Every tile ends where its bits do: so each of its symbols was read right.
#[test]
fn tiles_end_with_their_bits() {
    let mut films: Vec<(String, Vec<Packet>)> = Vec::new();
    if let Ok(named) = std::env::var("VEYLO_AV1") {
        for film in named.split_whitespace() {
            let demuxer = demux::open_source(film, &[]).expect("opens");
            films.push((film.into(), packets_of(demuxer).1));
        }
    } else {
        films.extend(CLIPS.iter().map(|clip| (clip.0.into(), open(clip).1)));
    }
    for (film, packets) in &films {
        let mut parser = Av1Parser::new();
        let mut slots: [Option<(Arc<Told>, [u32; 2])>; 8] = Default::default();
        let (mut tiles, mut wrong) = (0, 0);
        for packet in packets {
            let mut pending: Option<Pending> = None;
            for obu in split_obus(&packet.data).unwrap() {
                let sequence = parser.seq.as_ref();
                if sequence.is_some_and(|s| !s.in_operating_point(obu.temporal_id, obu.spatial_id))
                {
                    continue;
                }
                let mut data = obu.payload;
                if obu.obu_type == OBU_SEQUENCE_HEADER {
                    parser.set_sequence_header(data).unwrap();
                }
                if matches!(obu.obu_type, OBU_FRAME | OBU_FRAME_HEADER) {
                    let header = parser.parse_frame_header(data, obu.temporal_id, obu.spatial_id);
                    let header = header.unwrap();
                    data = &data[header.header_bytes..];
                    if header.show_existing_frame {
                        parser.finish_frame(&header);
                        if header.is_keyframe() {
                            let slot = &slots[usize::from(header.frame_to_show_map_idx)];
                            slots = std::array::from_fn(|_| slot.clone());
                        }
                        continue;
                    }
                    pending = Some(Pending {
                        header,
                        data: Vec::new(),
                        tiles: Vec::new(),
                    });
                }
                if !matches!(obu.obu_type, OBU_FRAME | OBU_TILE_GROUP) {
                    continue;
                }
                let now = pending.as_mut().unwrap();
                let group = Av1TileGroup::parse(data, &now.header).unwrap();
                let first = now.data.len();
                now.data.extend_from_slice(data);
                let places = group
                    .tiles
                    .iter()
                    .map(|t| first + t.offset..first + t.offset + t.size);
                now.tiles.extend(places);
                if !group.is_last(&now.header) {
                    continue;
                }
                let Pending {
                    header,
                    data,
                    tiles: places,
                } = pending.take().unwrap();
                let sequence = Arc::new(parser.seq.clone().unwrap());
                let told = Arc::new(Told::new(&header));
                let from = header
                    .ref_frame_idx
                    .map(|slot| slots[usize::from(slot)].clone());
                let from = if header.is_intra() {
                    Default::default()
                } else {
                    from
                };
                let others = Others {
                    told: from.each_ref().map(|from| Some(&*from.as_ref()?.0)),
                    sizes: from
                        .each_ref()
                        .map(|from| from.as_ref().map_or([1; 2], |f| f.1)),
                };
                let each: Vec<&[u8]> = places.iter().map(|t| &data[t.clone()]).collect();
                let (mut columns, mut odds) = (Vec::new(), None);
                let rules = told::begin(&header, &sequence, &others, &mut columns, &mut odds);
                let each = each.into_iter().chain(std::iter::repeat(&[][..]));
                let spare = read::Parts::default();
                for (tile, data) in columns.iter_mut().zip(each) {
                    tile.read(&rules, data, &spare, &mut |_| true);
                }
                told::end(&rules, &columns, &odds.unwrap(), &told);
                tiles += columns.len();
                wrong += columns.iter().filter(|c| !c.whole || !c.ended).count();
                parser.finish_frame(&header);
                for (i, slot) in slots.iter_mut().enumerate() {
                    if header.refresh_frame_flags >> i & 1 == 1 {
                        let size = [header.upscaled_width, header.frame_height];
                        *slot = Some((Arc::clone(&told), size));
                    }
                }
            }
        }
        assert!(tiles > 0 && wrong == 0, "{film}: {wrong} of {tiles} tiles");
    }
}

/// Writes the pictures of films to a folder (`VEYLO_AV1_OUT`), each plane as it is kept, to compare
/// them with what another decoder makes: for the app they are packed, and chroma of other sizes is
/// changed for that.
#[test]
fn pictures_as_they_are() {
    let (Ok(films), Ok(out)) = (std::env::var("VEYLO_AV1"), std::env::var("VEYLO_AV1_OUT")) else {
        return;
    };
    let films: Vec<&str> = films.split_whitespace().collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                while let Some(film) = films.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let name = film.rsplit('/').next().unwrap();
                    let name = name.rsplit_once('.').map_or(name, |(name, _)| name);
                    let file = std::fs::File::create(format!("{out}/{name}.yuv")).unwrap();
                    as_they_are(film, &mut std::io::BufWriter::new(file));
                }
            });
        }
    });
}
fn as_they_are(film: &str, out: &mut impl std::io::Write) {
    fn put<S: Sample>(frame: &Frame<S, ()>, out: &mut impl std::io::Write) {
        let shape = frame.shape;
        for (c, y) in (0..shape.planes).flat_map(|c| (0..shape.high(c)).map(move |y| (c, y))) {
            for v in frame.line(c, y) {
                let bytes = (v.get() as u16).to_le_bytes();
                out.write_all(&bytes[..if S::SMALL { 1 } else { 2 }])
                    .unwrap();
            }
        }
    }
    let (track, packets) = packets_of(demux::open_source(film, &[]).unwrap());
    let mut decoder = Av1Decoder::with_threads(&track, 3).unwrap();
    let config = decoder.config.clone();
    let _ = decoder.units(&config, &mut None);
    for packet in &packets {
        let mut shown = None;
        if let Err(e) = decoder.units(&packet.data, &mut shown) {
            println!("{film}: {e}");
        }
        match shown.map(|slot| slot.kept) {
            Some(Kept::Small(frame)) => put(&frame, out),
            Some(Kept::Deep(frame)) => put(&frame, out),
            None => {}
        }
    }
}
