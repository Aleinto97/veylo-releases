//! H.264 on the processor, by our own code (ITU-T H.264): pictures of 8 to 14 bits in 4:2:0, whole
//! ones and those of two fields, with every kind of slice and prediction films use. Other kinds of
//! chroma and what only video calls had (slice groups) go to a library, where the system has one.
//!
//! Every picture is made by one thread from its first bit to its smoothed edges, several pictures at
//! a time: one that is made from another waits for the rows it needs of it ([`frame`]). Nothing here
//! is `unsafe`, and whatever a damaged stream says, a picture always comes to its end.

mod bits;
mod edges;
mod frame;
mod groups;
mod inter;
mod intra;
pub(crate) mod key;
mod motion;
mod picture;
mod residual;
mod slice;
mod switch;
mod tables;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::bands::Sample;
use super::grain::GrainNow;
use super::reel::{ahead, pack, threads, Flight, Looks, Reel, Whole};
use super::threads::{Room as AnyRoom, Workers};
use super::{decode_error, Packed};
use crate::bitstream::h264::{
    recovery_frame_cnt, x264_build, ParsedNal, Pps, SliceHeader, SliceType, Sps, NAL_END_SEQUENCE,
    NAL_END_STREAM, NAL_PPS, NAL_SEI, NAL_SLICE, NAL_SLICE_DPA, NAL_SLICE_DPB, NAL_SLICE_DPC,
    NAL_SLICE_IDR, NAL_SPS,
};
use crate::bitstream::h264_dpb::{self, CurrentPicture, Dpb, DpbPicture, Part};
use crate::bitstream::{packet_nals, BitReader, ColorSignal, NalHeader, StreamLight, TrackUnits};
use crate::{Packet, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo};
use frame::{Frame, Rows, Size};
use picture::{Maker, Picture, Room, Spare};
use residual::Factors;
use slice::{lists_of_pairs, Job, Reference, Rest};

/// The largest picture any level allows, in macroblocks (8192 x 4352), and what all that are kept for
/// others may have together (table A-1).
const MOST: u32 = 139_264;
const MOST_KEPT: u32 = 696_320;

fn unsupported(what: &str) -> PlayerError {
    PlayerError::UnsupportedCodec(format!("H.264 {what}"))
}
/// Whether the pictures of a sequence are ones this decoder makes.
fn makes(sps: &Sps) -> Result<()> {
    if sps.bit_depth_luma_minus8 > 6 || sps.bit_depth_chroma_minus8 > 6 {
        return Err(unsupported("of more than 14 bits"));
    }
    let size = sps.pic_width_in_mbs() * sps.frame_height_in_mbs();
    if size > MOST || size * sps.max_num_ref_frames > MOST_KEPT {
        return Err(unsupported("of that size"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Pictures of one kind of sample
// ---------------------------------------------------------------------------

/// A slice as it came, with the pictures it names.
struct Slices {
    header: SliceHeader,
    pps: Arc<Pps>,
    factors: Arc<Factors>,
    data: Vec<u8>,
    /// Where it comes in three parts: its number, and the other two.
    apart: Option<(u32, Rest)>,
    lists: [Vec<Option<DpbPicture>>; 2],
}

/// Pictures under way and those others are made from.
struct Pictures<S: Sample> {
    size: Size,
    depth: [u32; 2],
    kept: HashMap<u32, Arc<Frame<S>>>,
    /// Those that may not be whole yet, or a field of them.
    flight: Flight,
}
impl<S: Sample> Pictures<S> {
    fn new(sps: &Sps) -> Self {
        Self {
            size: size_of(sps),
            depth: depth_of(sps),
            kept: HashMap::new(),
            flight: Flight::default(),
        }
    }
    /// Gives a picture, or a field of one, to a thread. `spare`: what stands in for a part nobody can
    /// read, and for a picture that a list names and nobody has.
    fn begin(
        &mut self,
        workers: &Workers,
        stop: &Arc<AtomicBool>,
        (number, cur): (u32, &CurrentPicture),
        sps: &Arc<Sps>,
        slices: Vec<Slices>,
        (spare, own_way): (Option<(u32, Part)>, bool),
    ) {
        let orders = [cur.top_field_order_cnt, cur.bottom_field_order_cnt];
        let part = cur.part;
        let rows = Rows::of(part, sps);
        let spare: Option<Spare<S>> =
            spare.and_then(|(id, part)| Some((Arc::clone(self.kept.get(&id)?), part)));
        let grey = || Arc::new(Frame::grey(self.size, number, self.depth));
        let mut empty = None;
        let mut jobs = Vec::with_capacity(slices.len());
        for slice in slices {
            let lists = slice.lists.map(|list| {
                let each = list.into_iter().map(|entry| {
                    let known = entry.as_ref().and_then(|p| {
                        let frame = Arc::clone(self.kept.get(&p.id)?);
                        Some(Reference {
                            frame,
                            part: p.part,
                            orders: [p.top_field_order_cnt, p.bottom_field_order_cnt],
                            long: p.reference() == h264_dpb::Reference::LongTerm,
                        })
                    });
                    known.unwrap_or_else(|| {
                        let (frame, part) = match &spare {
                            Some((frame, part)) => (frame, *part),
                            None => (&*empty.get_or_insert_with(grey), part),
                        };
                        Reference {
                            frame: Arc::clone(frame),
                            part,
                            orders,
                            long: false,
                        }
                    })
                });
                each.collect()
            });
            jobs.push(Job {
                header: slice.header,
                pps: slice.pps,
                factors: slice.factors,
                data: slice.data,
                apart: slice.apart.map(|(_, rest)| rest),
                lists: match rows {
                    Rows::Pairs => lists_of_pairs(lists),
                    _ => vec![lists],
                },
            });
        }
        // (Slices may come in any order: none needs another one of the same picture.)
        jobs.sort_by_key(|job| job.header.first_mb_in_slice);
        // (The second field of a frame joins the first one.)
        let frame = self
            .kept
            .entry(number)
            .or_insert_with(|| Arc::new(Frame::new(self.size, number, rows)));
        let frame = Arc::clone(frame);
        let own = Arc::new(Made(vec![Arc::clone(&frame)], part));
        let (depth, sps, stop) = (self.depth, Arc::clone(sps), Arc::clone(stop));
        workers.give(Box::new(move |room: &mut AnyRoom| {
            let promise = Promise(&frame, part, depth);
            let make = AssertUnwindSafe(|| {
                let picture = Picture {
                    part,
                    orders,
                    smooth: true,
                    own_way,
                };
                Maker::new(&frame, picture, &sps, room.of::<Room>(), spare, &stop).make(&jobs);
            });
            if catch_unwind(make).is_err() {
                log::error!("H.264: a picture was given up");
                #[cfg(test)]
                GIVEN_UP.fetch_add(1, Ordering::Relaxed);
            }
            drop(promise);
        }));
        // No more under way than there are threads, and one that waits for the next free one.
        self.flight.begin(own, workers.count() + 1);
    }
    /// Something to begin with, where the picture before is not there: nothing made from it is shown.
    fn stand_in(&mut self, number: u32) {
        let grey = Frame::grey(self.size, number, self.depth);
        self.kept.insert(number, Arc::new(grey));
    }
    /// Those whose second field never came.
    fn leave_alone(&self, pictures: &[DpbPicture]) {
        for picture in pictures.iter().filter(|p| p.there != Part::Whole) {
            if let Some(frame) = self.kept.get(&picture.id) {
                frame.leave_alone(picture.there);
            }
        }
    }
    fn keep(&mut self, used: &[u32]) {
        self.kept.retain(|id, _| used.contains(id));
    }
}
/// How many pictures their makers gave up: none should.
#[cfg(test)]
static GIVEN_UP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Whatever happens to its maker, a picture comes to its end: others wait for its rows.
struct Promise<'a, S: Sample>(&'a Frame<S>, Part, [u32; 2]);
impl<S: Sample> Drop for Promise<'_, S> {
    fn drop(&mut self) {
        self.0.fill(self.1, self.2);
    }
}
/// (Of planes that are made apart: each has a picture of its own.)
fn size_of(sps: &Sps) -> Size {
    let chroma = sps.chroma_array_type();
    Size {
        columns: sps.pic_width_in_mbs() as usize,
        rows: sps.frame_height_in_mbs() as usize,
        planes: if chroma == 0 { 1 } else { 3 },
        halved: match chroma {
            3 => [0, 0],
            2 => [1, 0],
            _ => [1, 1],
        },
    }
}
/// The bits of a sample, of luma and of chroma.
fn depth_of(sps: &Sps) -> [u32; 2] {
    let luma = 8 + sps.bit_depth_luma_minus8;
    match sps.chroma_array_type() {
        0 => [luma; 2],
        _ => [luma, 8 + sps.bit_depth_chroma_minus8],
    }
}

/// A picture, or a field of one, that is made or being made: in one frame, or in three, one for each plane.
struct Made<S: Sample>(Vec<Arc<Frame<S>>>, Part);
impl<S: Sample> Whole for Made<S> {
    fn ready(&self) -> bool {
        self.0.iter().all(|frame| frame.whole(self.1))
    }
    fn wait(&self) {
        self.0.iter().for_each(|frame| frame.wait(self.1));
    }
    fn pack(&self, looks: &Looks) -> Packed {
        match &self.0[..] {
            [one] => pack(
                (one.size.planes, one.size.halved),
                |c, y| one.line(c, y),
                looks,
            ),
            all => pack((all.len(), [0; 2]), |c, y| all[c].line(0, y), looks),
        }
    }
}

/// The two kinds: of all planes together, or, where a stream has its three planes made apart, of each.
enum Engine {
    Eight(Vec<Pictures<u8>>),
    Deep(Vec<Pictures<u16>>),
}
/// The same for either kind.
macro_rules! either {
    ($engine:expr, $all:ident => $do:expr) => {
        match $engine {
            Engine::Eight($all) => $do,
            Engine::Deep($all) => $do,
        }
    };
}
/// How many pictures one picture is made of.
fn apart(sps: &Sps) -> usize {
    if sps.separate_colour_plane_flag {
        3
    } else {
        1
    }
}
impl Engine {
    fn new(sps: &Sps) -> Self {
        if depth_of(sps) == [8; 2] {
            Self::Eight((0..apart(sps)).map(|_| Pictures::new(sps)).collect())
        } else {
            Self::Deep((0..apart(sps)).map(|_| Pictures::new(sps)).collect())
        }
    }
    fn fits(&self, sps: &Sps) -> bool {
        let (size, depth, many) = either!(self, all => (all[0].size, all[0].depth, all.len()));
        size == size_of(sps) && depth == depth_of(sps) && many == apart(sps)
    }
    /// Gives a picture, or a field of one, to the threads ([`Pictures::begin`]).
    fn begin(
        &mut self,
        workers: &Workers,
        stop: &Arc<AtomicBool>,
        this: (u32, &CurrentPicture),
        sps: &Arc<Sps>,
        slices: Vec<Slices>,
        with: (Option<(u32, Part)>, bool),
    ) {
        either!(self, all => {
            let mut parts: Vec<Vec<Slices>> = all.iter().map(|_| Vec::new()).collect();
            for slice in slices {
                let last = parts.len() - 1;
                parts[(slice.header.colour_plane_id as usize).min(last)].push(slice);
            }
            for (pictures, slices) in all.iter_mut().zip(parts) {
                pictures.begin(workers, stop, this, sps, slices, with);
            }
        });
    }
    fn whole(&self, id: u32) -> Option<Arc<dyn Whole>> {
        fn of<S: Sample>(all: &[Pictures<S>], id: u32) -> Option<Arc<dyn Whole>> {
            let frames = all.iter().map(|p| p.kept.get(&id).cloned());
            Some(Arc::new(Made(frames.collect::<Option<_>>()?, Part::Whole)))
        }
        either!(self, all => of(all, id))
    }
    fn stand_in(&mut self, number: u32) {
        either!(self, all => all.iter_mut().for_each(|p| p.stand_in(number)));
    }
    fn leave_alone(&self, pictures: &[DpbPicture]) {
        either!(self, all => all.iter().for_each(|p| p.leave_alone(pictures)));
    }
    fn keep(&mut self, used: &[u32]) {
        either!(self, all => all.iter_mut().for_each(|p| p.keep(used)));
    }
}
// ---------------------------------------------------------------------------
// The stream
// ---------------------------------------------------------------------------

/// The picture whose slices are coming in.
struct Pending {
    sps: Arc<Sps>,
    cur: CurrentPicture,
    pts_secs: f64,
    slices: Vec<Slices>,
    /// It is not to be made.
    skip: bool,
    /// The planes, a bit for each that is made apart, whose first macroblock came.
    begun: u8,
}
/// The stream was entered where it has no whole picture: each one mends a part of what the next are
/// made from, and from the `count`th on they are right.
#[derive(Clone, Copy)]
struct Refresh {
    began: u32,
    count: u32,
    /// Infinite until it is reached.
    shown_from: f64,
}

pub struct H264Decoder {
    /// A library, for a stream that turned out to be none for us.
    instead: Option<Box<dyn VideoDecoder>>,
    track: VideoTrackInfo,
    nal_length_size: u8,
    sps: HashMap<u32, Arc<Sps>>,
    /// As they came: how one is read depends on its sequence.
    pps: HashMap<u32, Vec<u8>>,
    sets: HashMap<u32, (Arc<Pps>, Arc<Factors>)>,
    dpb: Dpb,
    current: Option<Pending>,
    // (Before the threads, so that they are told to stop before they are waited for.)
    stop: Arc<AtomicBool>,
    engine: Option<Engine>,
    workers: Workers,
    /// How many pictures may wait to be shown while they are made.
    ahead: usize,
    /// The number of the next picture.
    number: u32,
    looks: HashMap<u32, Looks>,
    reel: Reel,
    need_keyframe: bool,
    recovery_point: Option<u32>,
    refresh: Option<Refresh>,
    /// Pictures shown before this one lean on what was before the place we began at.
    recovery_order: Option<i32>,
    light: StreamLight,
    grain: GrainNow,
    signal: ColorSignal,
    /// An x264 wrote it that did some things its own way ([`picture::Picture::own_way`]).
    own_way: bool,
}

impl H264Decoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        Self::with_threads(track, threads(track.width, track.height))
    }
    fn with_threads(track: &VideoTrackInfo, threads: usize) -> Result<Self> {
        if track.codec != VideoCodec::H264 {
            return Err(unsupported("is all this decoder makes"));
        }
        let units = TrackUnits::of(track)?;
        let mut it = Self {
            instead: None,
            track: track.clone(),
            nal_length_size: units.nal_length_size,
            sps: HashMap::new(),
            pps: HashMap::new(),
            sets: HashMap::new(),
            dpb: Dpb::new(),
            current: None,
            stop: Arc::default(),
            engine: None,
            ahead: ahead(track.fps, threads),
            workers: Workers::new("h264", threads),
            number: 0,
            looks: HashMap::new(),
            reel: Reel::default(),
            need_keyframe: true,
            recovery_point: None,
            refresh: None,
            recovery_order: None,
            light: StreamLight::default(),
            grain: GrainNow::default(),
            signal: ColorSignal::from_track(track),
            own_way: false,
        };
        for nal in &units.nals {
            if let Err(e) = it.note_set(nal) {
                log::warn!("H.264 parameter set of the container ignored: {e}");
            }
        }
        for sps in it.sps.values() {
            makes(sps)?;
        }
        Ok(it)
    }

    fn note_set(&mut self, raw: &[u8]) -> Result<()> {
        let nal = ParsedNal::new(raw)?;
        match nal.header.nal_unit_type {
            NAL_SPS => {
                let sps = Sps::parse(&nal.rbsp)?;
                self.sps.insert(sps.seq_parameter_set_id, Arc::new(sps));
                self.sets.clear();
                self.light.new_sequence();
            }
            NAL_PPS => {
                let (id, _) = Pps::peek_ids(&nal.rbsp)?;
                self.sets.remove(&id);
                self.pps.insert(id, nal.rbsp);
            }
            _ => {}
        }
        Ok(())
    }
    fn set(&mut self, id: u32) -> Result<(Arc<Sps>, Arc<Pps>, Arc<Factors>)> {
        let missing = || decode_error("H.264: a slice without its parameter set");
        let raw = self.pps.get(&id).ok_or_else(missing)?;
        let sps = self.sps.get(&Pps::peek_ids(raw)?.1).ok_or_else(missing)?;
        if let Some((pps, factors)) = self.sets.get(&id) {
            return Ok((Arc::clone(sps), Arc::clone(pps), Arc::clone(factors)));
        }
        let pps = Arc::new(Pps::parse(raw, sps)?);
        let factors = Arc::new(Factors::new(&pps));
        self.sets
            .insert(id, (Arc::clone(&pps), Arc::clone(&factors)));
        Ok((Arc::clone(sps), pps, factors))
    }

    fn read(&mut self, packet: &Packet) -> Result<()> {
        self.recovery_point = None;
        for raw in packet_nals(&packet.data, self.nal_length_size)? {
            let Ok(header) = NalHeader::parse(raw) else {
                continue;
            };
            match header.nal_unit_type {
                NAL_SPS | NAL_PPS => {
                    self.finish();
                    if let Err(e) = self.note_set(raw) {
                        log::warn!("ignoring parameter set: {e}");
                    }
                }
                NAL_SLICE | NAL_SLICE_DPA | NAL_SLICE_IDR => {
                    match self.slice(raw, packet.pts_secs) {
                        Err(e @ PlayerError::UnsupportedCodec(_)) => return Err(e),
                        Err(e) => log::warn!("dropping corrupt slice: {e}"),
                        Ok(()) => {}
                    }
                }
                NAL_SLICE_DPB | NAL_SLICE_DPC => {
                    if let Err(e) = self.rest_of_slice(raw) {
                        log::debug!("dropping corrupt part of a slice: {e}");
                    }
                }
                NAL_SEI => {
                    self.light.take_sei(&raw[1..]);
                    self.grain.take_sei(&raw[1..], true);
                    self.recovery_point = recovery_frame_cnt(&raw[1..]).or(self.recovery_point);
                    if let Some(build) = x264_build(raw) {
                        self.own_way = build < 151;
                    }
                }
                NAL_END_SEQUENCE | NAL_END_STREAM => self.finish(),
                _ => {}
            }
        }
        // Each packet is one picture.
        self.finish();
        Ok(())
    }

    fn slice(&mut self, raw: &[u8], pts_secs: f64) -> Result<()> {
        let nal = ParsedNal::new(raw)?;
        let (first, id) = SliceHeader::peek_pps_id(&nal.rbsp)?;
        let (sps, pps, factors) = self.set(id)?;
        let kind = (nal.header.nal_unit_type, nal.header.nal_ref_idc);
        let mut header = SliceHeader::parse(&nal.rbsp, kind.0, kind.1, &sps, &pps)?;
        if header.redundant_pic_cnt > 0 {
            return Ok(());
        }
        let switches = matches!(header.slice_type, SliceType::Sp | SliceType::Si);
        if switches && (sps.chroma_array_type() > 1 || depth_of(&sps) != [8; 2]) {
            return Err(decode_error("H.264: a slice that no such stream has"));
        }
        let mut apart = None;
        if kind.0 == NAL_SLICE_DPA {
            // (After its header: which parts belong together.)
            let mut bits = BitReader::new(&nal.rbsp);
            bits.skip_bits(header.header_bit_size)?;
            apart = Some((bits.read_ue()?, Rest::default()));
            header.header_bit_size = bits.position();
        }
        let (part, plane) = (Part::of(&header), 1 << header.colour_plane_id.min(2));
        // (Where its first macroblock comes once more, it is the next one.)
        let other = self.current.as_ref().is_none_or(|current| {
            current.cur.part != part || first == 0 && current.begun & plane > 0
        });
        if other {
            self.finish();
            makes(&sps)?;
            self.start(&sps, &header, pts_secs)?;
        }
        if let Some(current) = self.current.as_mut().filter(|_| first == 0) {
            current.begun |= plane;
        }
        let Some(current) = self.current.as_mut().filter(|current| !current.skip) else {
            return Ok(());
        };
        let lists = self.dpb.ref_pic_lists(&current.cur, &header)?;
        let none = self.dpb.references().all(|p| p.non_existing);
        if none && lists.iter().any(|list| !list.is_empty()) {
            log::debug!("H.264: a picture whose others are not there is left out");
            current.skip = true;
            return Ok(());
        }
        current.slices.push(Slices {
            header,
            pps,
            factors,
            data: nal.rbsp,
            apart,
            lists,
        });
        Ok(())
    }
    /// The second or third part of a slice that comes in three.
    fn rest_of_slice(&mut self, raw: &[u8]) -> Result<()> {
        let nal = ParsedNal::new(raw)?;
        let Some(current) = &mut self.current else {
            return Ok(());
        };
        let mut bits = BitReader::new(&nal.rbsp);
        let number = bits.read_ue()?;
        let plane = match current.sps.separate_colour_plane_flag {
            true => bits.read_bits(2)?,
            false => 0,
        };
        for slice in current.slices.iter_mut().rev() {
            let Some((_, rest)) = slice.apart.as_mut().filter(|(own, _)| *own == number) else {
                continue;
            };
            if slice.header.colour_plane_id != plane {
                continue;
            }
            if !slice.pps.redundant_pic_cnt_present_flag || bits.read_ue()? == 0 {
                let at = bits.position();
                rest[usize::from(nal.header.nal_unit_type == NAL_SLICE_DPC)] = Some((nal.rbsp, at));
            }
            break;
        }
        Ok(())
    }

    fn start(&mut self, sps: &Arc<Sps>, header: &SliceHeader, pts_secs: f64) -> Result<()> {
        let intra = header.slice_type.is_intra();
        let refresh = self.recovery_point.filter(|_| !intra);
        // One nobody needs, before the place a seek goes to, is not made at all.
        let passed = !self.need_keyframe
            && header.nal_ref_idc == 0
            && crate::bitstream::seek_skips_decode(self.reel.floor(), pts_secs);
        if passed || self.need_keyframe && !intra && refresh.is_none() {
            self.current = Some(Pending {
                sps: Arc::clone(sps),
                cur: CurrentPicture {
                    part: Part::of(header),
                    ..Default::default()
                },
                pts_secs,
                slices: Vec::new(),
                skip: true,
                begun: 0,
            });
            return Ok(());
        }
        if self.engine.as_ref().is_none_or(|engine| !engine.fits(sps)) {
            let rest = self.dpb.flush();
            self.show(rest);
            self.engine = Some(Engine::new(sps));
        }
        let restarts = header.is_idr() || header.has_mmco5();
        if restarts {
            self.recovery_order = None;
        }
        let (cur, shown) = self.dpb.begin_picture(sps, header)?;
        if let Some(engine) = self.engine.as_ref().filter(|_| cur.first.is_none()) {
            // The field before this picture stays alone.
            engine.leave_alone(self.dpb.pictures());
        }
        self.show(shown);
        let mut skip = false;
        if let Some(count) = refresh.filter(|_| self.need_keyframe) {
            self.refresh = Some(Refresh {
                began: cur.frame_num,
                count,
                shown_from: f64::INFINITY,
            });
            // Anything will do: nothing made from it is shown.
            let number = self.next_number();
            if let Some(engine) = &mut self.engine {
                engine.stand_in(number);
            }
            self.dpb.stand_in(number, &cur);
        } else if self.need_keyframe {
            if !restarts {
                self.recovery_order = Some(cur.poc());
            }
        } else if self.recovery_order.is_some_and(|order| cur.poc() < order) {
            log::debug!("H.264: a picture from before the place we began at is left out");
            skip = true;
        }
        self.need_keyframe = false;
        if let Some(refresh) = self.refresh.as_mut() {
            let most = sps.max_frame_num();
            let gone = (cur.frame_num + most - refresh.began) % most;
            let mended = intra || cur.is_reference() && gone >= refresh.count;
            if mended && refresh.shown_from.is_infinite() {
                refresh.shown_from = pts_secs;
            }
        }
        self.current = Some(Pending {
            sps: Arc::clone(sps),
            cur,
            pts_secs,
            slices: Vec::new(),
            skip,
            begun: 0,
        });
        Ok(())
    }
    /// How many pictures were made since it began.
    #[cfg(test)]
    pub(super) fn pictures_made(&self) -> u32 {
        self.number
    }
    fn next_number(&mut self) -> u32 {
        // (Two bits are for the part of a picture, and the last ones have a meaning of their own.)
        self.number = (self.number + 1) % (u32::MAX / 4);
        self.number
    }

    /// All slices of the picture are there: it is made, and those whose turn it is are shown.
    fn finish(&mut self) {
        let Some(pending) = self.current.take() else {
            return;
        };
        if pending.skip || pending.slices.is_empty() {
            return;
        }
        let Pending {
            sps,
            cur,
            pts_secs,
            slices,
            ..
        } = pending;
        let number = cur.first.unwrap_or_else(|| self.next_number());
        // The nearest picture is the likest: its lines where these are, or those of the field before
        // this one in its own frame.
        let known = self.dpb.references().filter(|p| !p.non_existing);
        let nearest = known.min_by_key(|p| p.poc().abs_diff(cur.poc())).map(|p| {
            let own = Some(p.id) == cur.first;
            (p.id, if own { cur.part.other() } else { cur.part })
        });
        let (this, with) = ((number, &cur), (nearest, self.own_way));
        let Some(engine) = &mut self.engine else {
            return;
        };
        engine.begin(&self.workers, &self.stop, this, &sps, slices, with);
        let color = ColorSignal {
            hdr_metadata: self.light.metadata,
            ..sps.color_signal()
        };
        let crop = [
            sps.crop_left(),
            sps.crop_top(),
            sps.cropped_width(),
            sps.cropped_height(),
        ];
        // (The second field has the grain of the first.)
        let grain = match cur.first {
            Some(_) => self.looks.get(&number).and_then(|l| l.grain.clone()),
            None => self.grain.next(cur.is_idr),
        };
        self.looks.insert(
            number,
            Looks {
                color: color.or(&self.signal).resolve(sps.guess_color_space()),
                crop: crop.map(|v| v as usize),
                depth: depth_of(&sps),
                grain,
                noise: None,
                levels: None,
            },
        );
        let shown = self.dpb.end_picture(cur, number, pts_secs);
        self.show(shown);
        let used: Vec<u32> = self.dpb.ids_in_use().collect();
        if let Some(engine) = &mut self.engine {
            engine.keep(&used);
        }
        self.looks.retain(|id, _| used.contains(id));
    }

    fn show(&mut self, pictures: Vec<DpbPicture>) {
        if let Some(engine) = &self.engine {
            engine.leave_alone(&pictures);
        }
        for picture in pictures {
            let looks = self.looks.get(&picture.id).cloned();
            let whole = self
                .engine
                .as_ref()
                .and_then(|engine| engine.whole(picture.id));
            let (Some(looks), Some(whole)) = (looks, whole) else {
                continue;
            };
            let pts_secs = picture.pts_secs;
            if self.refresh.is_some_and(|r| pts_secs < r.shown_from) {
                continue;
            }
            self.reel.show(whole, looks, pts_secs);
        }
    }

    fn forget(&mut self) {
        // What is under way comes to its end at once; what comes next is told by another word.
        self.stop.store(true, Ordering::Relaxed);
        self.stop = Arc::default();
        self.current = None;
        self.dpb.clear();
        self.engine = None;
        self.looks.clear();
        self.reel.clear();
        self.grain = GrainNow::default();
        self.need_keyframe = true;
        self.recovery_order = None;
        self.refresh = None;
    }
}
impl VideoDecoder for H264Decoder {
    fn name(&self) -> &str {
        match &self.instead {
            Some(other) => other.name(),
            None => "sw-h264 (veylo)",
        }
    }
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        if let Some(other) = &mut self.instead {
            return other.decode(packet);
        }
        match self.read(packet) {
            Err(e @ PlayerError::UnsupportedCodec(_)) => {
                let mut other = super::open_h264_library(&self.track).map_err(|_| e)?;
                other.set_seek_floor(self.reel.floor());
                let mut frames = self.reel.ready(0);
                frames.extend(other.decode(packet)?);
                self.forget();
                self.instead = Some(other);
                Ok(frames)
            }
            Err(e) => Err(e),
            Ok(()) => Ok(self.reel.ready(self.ahead)),
        }
    }
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        if let Some(other) = &mut self.instead {
            return other.flush();
        }
        self.finish();
        let rest = self.dpb.flush();
        self.show(rest);
        self.reel.end();
        self.need_keyframe = true;
        self.recovery_order = None;
        Ok(self.reel.ready(0))
    }
    fn reset(&mut self) -> Result<()> {
        if let Some(other) = &mut self.instead {
            return other.reset();
        }
        self.forget();
        self.reel.set_floor(None);
        Ok(())
    }
    fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
        self.reel.set_floor(floor_secs);
        if let Some(other) = &mut self.instead {
            other.set_seek_floor(floor_secs);
        }
    }
    /// Its pictures are shown like any other.
    fn previews_seeks(&self) -> bool {
        true
    }
    fn refreshing(&self) -> bool {
        self.refresh.is_some_and(|r| r.shown_from.is_infinite())
    }
}
impl Drop for H264Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
