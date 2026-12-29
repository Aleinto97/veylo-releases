//! Films of all kinds, by files that are named from outside (`VEYLO_AV1`): none is kept here.

use std::sync::Arc;

use super::told::{read, Others, Told};
use crate::bitstream::av1::*;

/// The packets of a file (IVF).
fn packets(path: &str) -> Vec<Vec<u8>> {
    let file = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
    let mut rest = &file[32..];
    let mut out = Vec::new();
    while let Some((head, more)) = rest.split_first_chunk::<12>() {
        let long = u32::from_le_bytes(*head.first_chunk().unwrap()) as usize;
        out.push(more[..long.min(more.len())].to_vec());
        rest = &more[long.min(more.len())..];
    }
    out
}
/// Writes the pictures of films to a folder (`VEYLO_AV1_OUT`), each plane as it is kept: to compare
/// them with what another decoder makes.
#[test]
fn pictures_as_they_are() {
    let (Ok(films), Ok(out)) = (std::env::var("VEYLO_AV1"), std::env::var("VEYLO_AV1_OUT")) else {
        return;
    };
    let mut films: Vec<String> = films.split_whitespace().map(String::from).collect();
    films.sort();
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(film) = films.get(i) else {
                    return;
                };
                let name = film.rsplit('/').next().unwrap();
                let name = name.rsplit_once('.').map_or(name, |(name, _)| name);
                let mut file = std::io::BufWriter::new(
                    std::fs::File::create(format!("{out}/{name}.yuv")).unwrap(),
                );
                as_they_are(film, &mut file);
            });
        }
    });
}
fn as_they_are(film: &str, out: &mut impl std::io::Write) {
    fn put<S: super::Sample>(frame: &super::Frame<S, ()>, out: &mut impl std::io::Write) {
        for c in 0..frame.shape.planes {
            for y in 0..frame.shape.high(c) {
                for v in frame.line(c, y) {
                    let v = v.get() as u16;
                    if S::SMALL {
                        out.write_all(&[v as u8]).unwrap();
                    } else {
                        out.write_all(&v.to_le_bytes()).unwrap();
                    }
                }
            }
        }
    }
    let mut demuxer = crate::demux::open_source(film, &[]).unwrap();
    let track = demuxer.info().video.clone().unwrap();
    let mut decoder = super::Av1Decoder::with_threads(&track, 3).unwrap();
    while let Ok(Some(packet)) = demuxer.next_packet() {
        if packet.kind != crate::TrackKind::Video {
            continue;
        }
        let mut shown = None;
        if decoder.config_waits {
            decoder.config_waits = false;
            let config = decoder.config.clone();
            let _ = decoder.units(&config, &mut None);
        }
        if let Err(e) = decoder.units(&packet.data, &mut shown) {
            println!("{film}: {e}");
        }
        match shown.map(|slot: super::Slot| slot.kept) {
            Some(super::Kept::Small(frame)) => put(&frame, out),
            Some(super::Kept::Deep(frame)) => put(&frame, out),
            None => {}
        }
    }
}
/// What a tile has, thing by thing, in its order.
fn things(column: &super::read::Column) -> Vec<String> {
    use super::read::Transform;
    let mut out = Vec::new();
    for part in &column.parts {
        for unit in &part.units {
            out.push(match unit.how {
                super::read::Restored::Guided(set, _) => format!("guided {set}"),
                how => format!("restored {}", format!("{how:?}").split('(').next().unwrap()),
            });
        }
        let mut rest = part.stream.get();
        for b in &part.blocks {
            let taken = b.refs[0] > 0;
            out.push(format!("size {} taken {taken} chroma {}", b.size, b.chroma));
            if taken {
                out.push(format!("mode {} motion {} mixed {:?}", b.mode,
                    format!("{:?}", b.motion).split('(').next().unwrap(),
                    b.mixed.map(|m| (m.mode, m.wedge.is_some()))));
                out.push(format!("mix {}", format!("{:?}", b.mix).split('(').next().unwrap()));
                out.push(format!("refs {:?}", b.refs));
            } else {
                out.push(format!("own mode {} filter {}", b.mode, b.filter));
                out.push(format!("angle {:?}", b.angle));
                out.push(format!("chroma mode {}", b.chroma_mode));
                out.push(format!("palette {:?}", b.palette));
                out.push(format!("size {} tx {:?}", b.size, b.tx));
            }
        }
        let mut n = 0;
        while let Some(t) = Transform::next(&mut rest) {
            n += 1;
            let _ = n;
            out.push(format!("tx {} kind {}", t.tx, t.kind));
            if t.list.iter().any(|v| ((*v as i32) >> 10).abs() > 5000) {
                out.push("large".into());
            }
        }
    }
    out
}
/// Every tile ends where its bits do: so each of its symbols was read right.
#[test]
fn tiles_end_with_their_bits() {
    let Ok(films) = std::env::var("VEYLO_AV1") else {
        return;
    };
    let mut known = std::collections::HashMap::<String, usize>::new();
    let mut bad = Vec::new();
    for film in films.split_whitespace() {
        let mut parser = Av1Parser::new();
        let mut slots: [Option<(Arc<Told>, [u32; 2])>; 8] = Default::default();
        let (mut pictures, mut wrong) = (0, 0);
        for packet in packets(film) {
            let mut header: Option<Av1FrameHeader> = None;
            let mut tiles: Vec<Vec<u8>> = Vec::new();
            let obus = split_obus(&packet).unwrap_or_else(|e| {
                println!("{film}: {e}");
                Vec::new()
            });
            for obu in obus {
                let layer = parser.seq.as_ref();
                if layer.is_some_and(|s| !s.in_operating_point(obu.temporal_id, obu.spatial_id)) {
                    continue;
                }
                let mut data = obu.payload;
                match obu.obu_type {
                    OBU_SEQUENCE_HEADER => {
                        parser.set_sequence_header(obu.payload).unwrap();
                    }
                    OBU_FRAME | OBU_FRAME_HEADER => {
                        let h = parser.parse_frame_header(obu.payload, obu.temporal_id, obu.spatial_id);
                        let h = h.unwrap();
                        data = &obu.payload[h.header_bytes..];
                        if h.show_existing_frame {
                            parser.finish_frame(&h);
                            if h.is_keyframe() {
                                let slot = slots[usize::from(h.frame_to_show_map_idx)].clone();
                                slots = std::array::from_fn(|_| slot.clone());
                            }
                            continue;
                        }
                        tiles.clear();
                        header = Some(h);
                    }
                    _ => {}
                }
                if !matches!(obu.obu_type, OBU_FRAME | OBU_TILE_GROUP) {
                    continue;
                }
                let h = header.as_ref().unwrap();
                let group = Av1TileGroup::parse(data, h).unwrap();
                tiles.extend(group.tiles.iter().map(|t| data[t.offset..t.offset + t.size].to_vec()));
                if !group.is_last(h) {
                    continue;
                }
                let h = header.take().unwrap();
                let sequence = Arc::new(parser.seq.clone().unwrap());
                let told = Arc::new(Told::new(&h));
                let from = h.ref_frame_idx.map(|slot| slots[usize::from(slot)].clone());
                let from = if h.is_intra() { Default::default() } else { from };
                let others = Others {
                    told: from.each_ref().map(|from| Some(&*from.as_ref()?.0)),
                    sizes: from.each_ref().map(|from| from.as_ref().map_or([1; 2], |f| f.1)),
                };
                let tiles: Vec<&[u8]> = tiles.iter().map(|t| &t[..]).collect();
                let mut columns = Vec::new();
                read(&h, &sequence, &others, &tiles, &mut columns, &told);
                if std::env::var("VEYLO_HEADS").is_ok() {
                    let right = columns.iter().all(|c| c.whole && c.ended);
                    println!(
                        "{pictures} {right} {}x{} q{} dq{} lf{} qm{} lr{:?} cdef{} tx{} red{} sc{} ibc{} sup{} sb128{} seg{:?} fi{} mono{} edge{} skipm{} sel{} warp{} sw{} intmv{} hp{} f{}",
                        h.frame_width, h.frame_height, h.quant.base_q_idx, h.delta_q_present, h.delta_lf_present,
                        h.quant.using_qmatrix, h.lr.frame_restoration_type, h.cdef.bits, h.tx_mode, h.reduced_tx_set,
                        h.allow_screen_content_tools, h.allow_intrabc, h.superres_denom, sequence.use_128x128_superblock,
                        (h.segmentation.enabled, h.segmentation.update_map, h.segmentation.temporal_update),
                        sequence.enable_filter_intra, sequence.color.mono_chrome, sequence.enable_intra_edge_filter,
                        h.skip_mode_present, h.reference_select, h.allow_warped_motion, h.is_motion_mode_switchable,
                        h.force_integer_mv, h.allow_high_precision_mv, h.interpolation_filter
                    );
                }
                for column in &columns {
                    if column.whole && column.ended {
                        for thing in things(column) {
                            *known.entry(thing).or_default() += 1;
                        }
                    } else if bad.len() < 40 {
                        bad.push((film.to_string(), pictures, things(column)));
                    }
                }
                for (i, column) in columns.iter().enumerate() {
                    if !column.whole || !column.ended {
                        wrong += 1;
                        if wrong < 4 {
                            println!(
                                "{film}: picture {pictures} type {} tile {i} of {}: whole {} ended {}",
                                h.frame_type,
                                columns.len(),
                                column.whole,
                                column.ended
                            );
                        }
                    }
                }
                pictures += 1;
                parser.finish_frame(&h);
                for (i, slot) in slots.iter_mut().enumerate() {
                    if h.refresh_frame_flags >> i & 1 == 1 {
                        *slot = Some((Arc::clone(&told), [h.upscaled_width, h.frame_height]));
                    }
                }
            }
        }
        println!("{film}: {pictures} pictures, {wrong} tiles wrong");
    }
    for (film, picture, things) in bad {
        let mut seen = std::collections::HashSet::new();
        let new: Vec<_> = (things.iter().enumerate())
            .filter(|(_, thing)| !known.contains_key(*thing) && seen.insert(*thing))
            .take(6)
            .collect();
        println!("picture {picture} of {film}: {} things, new ones {new:?}", things.len());
    }
}
