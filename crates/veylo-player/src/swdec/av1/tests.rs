//! Small clips whose pictures are known (`clips/make.sh`), whole and damaged; and films that are named
//! from outside (`VEYLO_AV1`), of which none is kept here.

use super::making::GIVEN_UP;
use super::told::{self, Others, Told};
use super::*;
use crate::demux;
use crate::swdec::bands::Sample;
use crate::swdec::clips::{self, clip, open, packets_of, Clip};

const CLIPS: [Clip; 10] = [
    clip!("frames", 14, Some(0x87ed_5123_b436_1cf9), 100),
    // With film grain, and matrices that make some frequencies coarser.
    clip!("deep", 10, Some(0x4c71_28d1_681f_7899), 100),
    // Segments, too, and quantisers and filters that change from block to block.
    clip!("tiles", 6, Some(0xaa0e_f871_c3bb_e301), 30),
    clip!("exact", 3, Some(0xa29e_d03b_fd68_f1aa), 100),
    // Motions of the whole picture that lead far out of it.
    clip!("shaken", 16, Some(0x90d6_4d1a_1b46_aed1), 12),
    // Made less wide than it is shown, and some smaller than those they are made from.
    clip!("narrow", 8, Some(0xe74b_f7d9_e826_7c1d), 50),
    // Few colours, and blocks copied from elsewhere in their picture.
    clip!("screen", 6, Some(0x3c91_a143_81b0_2ee9), 80),
    clip!("half", 6, None, 80),
    clip!("full", 6, None, 80),
    clip!("grey", 6, None, 100),
];
fn make(track: &VideoTrackInfo, threads: usize) -> Box<dyn VideoDecoder> {
    Box::new(Av1Decoder::with_threads(track, threads).unwrap())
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
    clips::damage(&CLIPS, make, &GIVEN_UP, 0, 0);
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
        films.extend(CLIPS.iter().map(|clip| (clip.name.into(), open(clip).1)));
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
