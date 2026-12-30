//! HEVC on the processor, by our own code (ITU-T H.265): pictures of 8 to 16 bits, without colour or
//! with chroma of any size, and all that films and cameras use: the range extensions as well, but
//! not those for screens, for several layers and for three dimensions.
//!
//! Every picture is made by one thread from its first bit to its last filter, several pictures at a
//! time: one that is made from another waits for the lines it needs of it ([`super::bands`]). Nothing
//! here is `unsafe`, and whatever a damaged stream says, a picture always comes to its end.

mod contexts;
mod edges;
mod inter;
mod intra;
pub(crate) mod key;
mod motion;
mod offsets;
mod picture;
mod residual;
mod sums;
mod tables;
#[cfg(test)]
mod tests;
mod transform;
mod tree;

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use veylo_base::log;

use super::bands::{Frame, Shape, Shelf};
use super::decode_error;
use super::grain::GrainNow;
use super::reel::{ahead, threads, Flight, Looks, Reel, Whole};
use super::threads::{Room, Workers};
use crate::bitstream::hevc::{
    is_irap, is_slice, is_sub_layer_non_ref, HevcNalHeader, ParsedNal, Pps, SliceSegmentHeader,
    Sps, NAL_AUD, NAL_EOB, NAL_EOS, NAL_PPS, NAL_PREFIX_SEI, NAL_SPS, NAL_SUFFIX_SEI,
};
use crate::bitstream::hevc_dpb::{CurrentPicture, HevcDpb, HevcPicture, Reference as Kept};
use crate::bitstream::{packet_nals, ColorSignal, StreamLight, TrackUnits};
use crate::{Packet, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo};
use motion::{Lists, Notes, Reference};
use picture::{
    depth_of, shape_of, Deep, Deepest, Eight, Factors, Kind, Layout, Maker, Own, Plan, Segment,
    Slice,
};

/// The largest picture any level allows, in samples (table A.8: level 7, 16384 x 8704), and what all
/// that are kept for others may have together: six of 8192 x 9792, as films made to be looked around
/// in have at most, or of 8192 x 4352 where a program has little memory to itself.
const MOST: u64 = 142_606_336;
const MOST_SIDE: u32 = 16_384;
const MOST_KEPT: u64 = if cfg!(target_pointer_width = "64") {
    6 * 80_216_064
} else {
    6 * 35_651_584
};

fn unsupported(what: &str) -> PlayerError {
    PlayerError::UnsupportedCodec(format!("HEVC {what}"))
}
/// Whether the pictures of a sequence are ones this decoder makes, and its numbers fit each other.
fn makes(sps: &Sps) -> Result<()> {
    let (wide, high) = (
        sps.pic_width_in_luma_samples,
        sps.pic_height_in_luma_samples,
    );
    let whole = |v: u32| v.is_multiple_of(1 << sps.min_cb_log2_size_y());
    if !whole(wide) || !whole(high) {
        return Err(unsupported("of a size that is no whole number of blocks"));
    }
    let size = u64::from(wide) * u64::from(high);
    let kept = size * sps.max_dec_pic_buffering() as u64;
    if wide.max(high) > MOST_SIDE || size > MOST || kept > MOST_KEPT {
        return Err(unsupported("of that size"));
    }
    if sps.ctb_log2_size_y() < 4 {
        return Err(unsupported("in blocks smaller than any"));
    }
    if sps.separate_colour_plane_flag {
        return Err(unsupported("whose planes are pictures of their own"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Pictures of one kind of sample
// ---------------------------------------------------------------------------

/// A segment of a slice as it came.
struct Arrived {
    header: SliceSegmentHeader,
    /// The pictures it names, if it begins a slice.
    lists: [Vec<Option<HevcPicture>>; 2],
    data: Vec<u8>,
    parts: Vec<usize>,
}
/// A picture whose segments are all there.
struct Ready {
    number: u32,
    order: i32,
    sps: Arc<Sps>,
    pps: Arc<Pps>,
    layout: Arc<Layout>,
    factors: Option<Arc<Factors>>,
    segments: Vec<Arrived>,
    /// Which picture stands in for a part nobody can read, if it is still there.
    spare: u32,
}

/// What makes pictures of one kind of sample, and keeps those others are made from.
trait Engine: Send {
    fn fits(&self, sps: &Sps) -> bool;
    fn begin(&mut self, workers: &Workers, stop: &Arc<AtomicBool>, picture: Ready);
    fn whole(&self, number: u32) -> Option<Arc<dyn Whole>>;
    fn keep(&mut self, used: &[u32]);
    /// Whether a picture has the sums its stream tells. Waits until it is whole.
    fn agrees(&self, number: u32, sums: &sums::Sums) -> Option<bool>;
}
/// Which [`Kind`] the pictures of a sequence are of.
enum Size {
    Eight,
    Deep,
    Deepest,
}
fn kind_of(sps: &Sps) -> Size {
    let depth = depth_of(sps);
    if sps.extended_precision_processing_flag || depth.iter().any(|depth| *depth > 12) {
        Size::Deepest
    } else if depth == [8; 2] {
        Size::Eight
    } else {
        Size::Deep
    }
}
fn engine_for(sps: &Sps) -> Box<dyn Engine> {
    match kind_of(sps) {
        Size::Eight => Box::new(Pictures::<Eight>::new(sps)),
        Size::Deep => Box::new(Pictures::<Deep>::new(sps)),
        Size::Deepest => Box::new(Pictures::<Deepest>::new(sps)),
    }
}
struct Pictures<K: Kind> {
    shape: Shape,
    depth: [u32; 2],
    precise: bool,
    kept: HashMap<u32, Arc<Frame<K::S, Notes>>>,
    flight: Flight,
    shelf: Arc<Shelf<K::S>>,
}
impl<K: Kind> Pictures<K> {
    fn new(sps: &Sps) -> Self {
        Self {
            shape: shape_of(sps),
            depth: depth_of(sps),
            precise: sps.extended_precision_processing_flag,
            kept: HashMap::new(),
            flight: Flight::default(),
            shelf: Arc::default(),
        }
    }
    /// One that is grey all over, for want of a better one.
    fn grey(&self, number: u32) -> Arc<Frame<K::S, Notes>> {
        let frame = Frame::new(self.shape, number, 0, &self.shelf);
        frame.fill(self.depth, || None);
        Arc::new(frame)
    }
}
impl<K: Kind> Engine for Pictures<K> {
    fn fits(&self, sps: &Sps) -> bool {
        self.shape == shape_of(sps)
            && self.depth == depth_of(sps)
            && self.precise == sps.extended_precision_processing_flag
    }
    fn begin(&mut self, workers: &Workers, stop: &Arc<AtomicBool>, picture: Ready) {
        let Ready {
            number,
            order,
            sps,
            pps,
            layout,
            factors,
            segments: arrived,
            spare,
        } = picture;
        let spare = self.kept.get(&spare).cloned();
        let mut grey = None;
        // Which pictures this one is made from: each has a number of its own among them.
        let mut seats: Vec<u32> = Vec::new();
        let mut slices: Vec<Slice<K>> = Vec::new();
        let mut segments = Vec::with_capacity(arrived.len());
        for segment in arrived {
            let dependent = segment.header.dependent_slice_segment_flag;
            let address = segment.header.slice_segment_address as usize;
            if !dependent {
                let lists: Lists<K> = segment.lists.map(|list| {
                    let each = list.into_iter().map(|entry| {
                        let known = entry
                            .as_ref()
                            .and_then(|p| Some((self.kept.get(&p.id).cloned()?, p)));
                        let (frame, order, long) = match known {
                            Some((frame, p)) => (frame, p.poc, p.reference == Kept::LongTerm),
                            None => {
                                let frame = spare.clone().unwrap_or_else(|| {
                                    Arc::clone(grey.get_or_insert_with(|| self.grey(number)))
                                });
                                (frame, order, false)
                            }
                        };
                        let seat = seats.iter().position(|seat| *seat == frame.number);
                        let seat = seat.unwrap_or_else(|| {
                            seats.push(frame.number);
                            seats.len() - 1
                        });
                        Reference {
                            frame,
                            order,
                            long,
                            seat: seat.min(254) as u8,
                        }
                    });
                    each.collect()
                });
                slices.push(Slice::new(segment.header, lists, order, &sps, &pps));
            }
            let Some(slice) = slices.len().checked_sub(1) else {
                continue;
            };
            segments.push(Segment {
                slice,
                first: layout.order[address] as usize,
                dependent,
                data: segment.data,
                parts: segment.parts,
            });
        }
        // (They may come in any order, and twice.)
        segments.sort_by_key(|segment| segment.first);
        segments.dedup_by_key(|segment| segment.first);
        let rows = layout.rows;
        let frame = Arc::new(Frame::new(self.shape, number, rows, &self.shelf));
        self.kept.insert(number, Arc::clone(&frame));
        let plan = Plan {
            sps,
            pps,
            layout,
            factors,
            slices,
            segments,
            order,
            smooth: true,
            spare,
        };
        let (stop, shelf, depth) = (Arc::clone(stop), Arc::clone(&self.shelf), self.depth);
        let own = Arc::clone(&frame);
        workers.give(Box::new(move |room: &mut Room| {
            let promise = Promise(&*own, depth);
            let make = AssertUnwindSafe(|| {
                Maker::<K>::new(&own, &plan, room.of::<Own<K>>(), &shelf, &stop).make();
            });
            if catch_unwind(make).is_err() {
                log::error!("HEVC: a picture was given up");
                #[cfg(test)]
                GIVEN_UP.fetch_add(1, Ordering::Relaxed);
            }
            drop(promise);
        }));
        // No more under way than there are threads, and one that waits for the next free one.
        self.flight.begin(frame, workers.count() + 1);
    }
    fn whole(&self, number: u32) -> Option<Arc<dyn Whole>> {
        let frame = Arc::clone(self.kept.get(&number)?);
        Some(frame)
    }
    fn keep(&mut self, used: &[u32]) {
        self.kept.retain(|id, _| used.contains(id));
    }
    fn agrees(&self, number: u32, sums: &sums::Sums) -> Option<bool> {
        let frame = self.kept.get(&number)?;
        let sizes: Vec<(usize, u32)> = (0..self.shape.planes)
            .map(|c| (self.shape.high(c), self.depth[usize::from(c > 0)]))
            .collect();
        frame.wait();
        Some(sums::made(sums, &sizes, |c, y| frame.line(c, y)) == *sums)
    }
}
/// How many pictures their makers gave up: none should.
#[cfg(test)]
static GIVEN_UP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Whatever happens to its maker, a picture comes to its end: others wait for its lines.
struct Promise<'a, S: super::bands::Sample>(&'a Frame<S, Notes>, [u32; 2]);
impl<S: super::bands::Sample> Drop for Promise<'_, S> {
    fn drop(&mut self) {
        self.0.fill(self.1, || None);
    }
}

// ---------------------------------------------------------------------------
// The stream
// ---------------------------------------------------------------------------

/// All that a picture parameter set stands for.
#[derive(Clone)]
struct Set {
    sps: Arc<Sps>,
    pps: Arc<Pps>,
    layout: Arc<Layout>,
    factors: Option<Arc<Factors>>,
}
impl Set {
    /// `raw`: the picture parameter set as it came.
    fn new(raw: &[u8], sps: &Arc<Sps>) -> Result<Self> {
        makes(sps)?;
        let pps = Pps::parse(raw, sps)?;
        let layout = Layout::new(sps, &pps).ok_or_else(|| decode_error("HEVC: tiles"))?;
        let factors = sps
            .scaling_list_enabled_flag
            .then(|| Arc::new(Factors::new(&pps.scaling_list)));
        Ok(Self {
            sps: Arc::clone(sps),
            pps: Arc::new(pps),
            layout: Arc::new(layout),
            factors,
        })
    }
}
/// The picture whose segments are coming in.
struct Pending {
    set: Set,
    cur: CurrentPicture,
    pts_secs: f64,
    segments: Vec<Arrived>,
    /// The header of the last slice, for the segments that depend on it.
    header: Option<SliceSegmentHeader>,
}

pub struct HevcDecoder {
    nal_length_size: u8,
    sps: HashMap<u32, Arc<Sps>>,
    /// As they came: how one is read depends on its sequence.
    pps: HashMap<u32, Vec<u8>>,
    sets: HashMap<u32, Set>,
    dpb: HevcDpb,
    current: Option<Pending>,
    // (Before the threads, so that they are told to stop before they are waited for.)
    stop: Arc<AtomicBool>,
    engine: Option<Box<dyn Engine>>,
    workers: Workers,
    /// How many pictures may wait to be shown while they are made.
    ahead: usize,
    /// The number of the next picture.
    number: u32,
    looks: HashMap<u32, Looks>,
    reel: Reel,
    need_keyframe: bool,
    light: StreamLight,
    grain: GrainNow,
    signal: ColorSignal,
    /// The base layer of Dolby Vision's profile 5, whatever the stream says of its colours.
    dolby_vision_ipt: bool,
    /// Pictures that had the sums their stream tells, and those that had not, where that is asked.
    agreed: Option<[u32; 2]>,
    /// The sums of the picture whose segments are coming in.
    told: Option<sums::Sums>,
}

impl HevcDecoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        Self::with_threads(track, threads(track.width, track.height))
    }
    fn with_threads(track: &VideoTrackInfo, threads: usize) -> Result<Self> {
        if track.codec != VideoCodec::Hevc {
            return Err(unsupported("is all this decoder makes"));
        }
        let units = TrackUnits::of(track)?;
        let mut it = Self {
            nal_length_size: units.nal_length_size,
            sps: HashMap::new(),
            pps: HashMap::new(),
            sets: HashMap::new(),
            dpb: HevcDpb::new(),
            current: None,
            stop: Arc::default(),
            engine: None,
            ahead: ahead(track.fps, threads),
            workers: Workers::new("hevc", threads),
            number: 0,
            looks: HashMap::new(),
            reel: Reel::default(),
            need_keyframe: true,
            light: StreamLight::default(),
            grain: GrainNow::default(),
            signal: ColorSignal::from_track(track),
            dolby_vision_ipt: track.dolby_vision_ipt(),
            agreed: None,
            told: None,
        };
        for nal in &units.nals {
            it.note(nal);
        }
        for sps in it.sps.values() {
            makes(sps)?;
        }
        Ok(it)
    }

    /// A unit that is no part of a picture, in the stream or in what the container says of it.
    fn note(&mut self, raw: &[u8]) {
        let Ok(header) = HevcNalHeader::parse(raw) else {
            return;
        };
        if header.nuh_layer_id != 0 {
            return;
        }
        match header.nal_unit_type {
            NAL_SPS | NAL_PPS => {
                if let Err(e) = self.note_set(raw) {
                    log::warn!("HEVC parameter set ignored: {e}");
                }
            }
            kind @ (NAL_PREFIX_SEI | NAL_SUFFIX_SEI) => {
                self.light.take_sei(&raw[2..]);
                self.grain.take_sei(&raw[2..], false);
                if let (NAL_SUFFIX_SEI, Some(_), Some(current)) = (kind, self.agreed, &self.current)
                {
                    let planes = shape_of(&current.set.sps).planes;
                    self.told = sums::told(&raw[2..], planes).or(self.told.take());
                }
            }
            _ => {}
        }
    }
    /// From here on every picture is compared with the sums its stream tells. (For tests: it waits
    /// for each of them.)
    #[doc(hidden)]
    pub fn compare_sums(&mut self) {
        self.agreed = Some([0; 2]);
    }
    /// How many had them, and how many had not.
    #[doc(hidden)]
    pub fn sums_compared(&self) -> [u32; 2] {
        self.agreed.unwrap_or_default()
    }
    /// How many pictures were made since it began.
    #[cfg(test)]
    pub(super) fn pictures_made(&self) -> u32 {
        self.number
    }
    fn note_set(&mut self, raw: &[u8]) -> Result<()> {
        let nal = ParsedNal::new(raw)?;
        if nal.header.nal_unit_type == NAL_SPS {
            let sps = Sps::parse(&nal.rbsp)?;
            self.light.new_sequence();
            let id = sps.sps_seq_parameter_set_id;
            // (Most streams say the same one again and again.)
            if self.sps.get(&id).is_none_or(|old| **old != sps) {
                self.sps.insert(id, Arc::new(sps));
                self.sets.clear();
            }
        } else {
            let (id, _) = Pps::peek_ids(&nal.rbsp)?;
            if self.pps.get(&id) != Some(&nal.rbsp) {
                self.sets.remove(&id);
                self.pps.insert(id, nal.rbsp);
            }
        }
        Ok(())
    }
    fn set(&mut self, id: u32) -> Result<Set> {
        if let Some(set) = self.sets.get(&id) {
            return Ok(set.clone());
        }
        let missing = || decode_error("HEVC: a slice without its parameter set");
        let raw = self.pps.get(&id).ok_or_else(missing)?;
        let sps = self.sps.get(&Pps::peek_ids(raw)?.1).ok_or_else(missing)?;
        let set = Set::new(raw, sps)?;
        self.sets.insert(id, set.clone());
        Ok(set)
    }

    fn read(&mut self, packet: &Packet) -> Result<()> {
        // A picture has begun in this packet, and with it another one that does not belong there:
        // some cameras leave one behind. (Where there are two on purpose, something stands between.)
        let (mut begun, mut stray) = (false, false);
        for raw in packet_nals(&packet.data, self.nal_length_size)? {
            let Ok(header) = HevcNalHeader::parse(raw) else {
                continue;
            };
            if header.nuh_layer_id != 0 {
                continue;
            }
            if matches!(
                header.nal_unit_type,
                NAL_SPS | NAL_PPS | NAL_AUD | NAL_EOS | NAL_EOB
            ) {
                (begun, stray) = (false, false);
            }
            match header.nal_unit_type {
                NAL_SPS | NAL_PPS => {
                    self.finish();
                    self.note(raw);
                }
                kind if is_slice(kind) => {
                    if raw.get(2).is_some_and(|byte| byte >> 7 == 1) {
                        (begun, stray) = (true, begun);
                    }
                    if stray {
                        continue;
                    }
                    match self.segment(raw, packet.pts_secs) {
                        Err(e @ PlayerError::UnsupportedCodec(_)) => return Err(e),
                        Err(e) => log::warn!("dropping corrupt slice: {e}"),
                        Ok(()) => {}
                    }
                }
                NAL_AUD => self.finish(),
                NAL_EOS | NAL_EOB => {
                    self.finish();
                    self.dpb.end_of_sequence();
                }
                _ => self.note(raw),
            }
        }
        // Each packet is one picture.
        self.finish();
        Ok(())
    }

    fn segment(&mut self, raw: &[u8], pts_secs: f64) -> Result<()> {
        let nal = ParsedNal::new(raw)?;
        let (first, id) = SliceSegmentHeader::peek_pps_id(&nal.rbsp, nal.header.nal_unit_type)?;
        if first {
            self.finish();
        }
        let set = match &self.current {
            Some(current) if current.set.pps.pps_pic_parameter_set_id == id => current.set.clone(),
            _ => self.set(id)?,
        };
        let before = self.current.as_ref().and_then(|c| c.header.as_ref());
        let header = SliceSegmentHeader::parse(&nal.rbsp, &nal.header, &set.sps, &set.pps, before)?;
        if first {
            self.start(set, &header, pts_secs)?;
        }
        let Some(current) = &mut self.current else {
            // (Of a picture that is not made, or whose first segment never came.)
            return Ok(());
        };
        let mut lists = [Vec::new(), Vec::new()];
        if !header.dependent_slice_segment_flag {
            lists = self.dpb.ref_pic_lists(&current.cur, &header)?;
            current.header = Some(header.clone());
        }
        let parts = parts_of(&nal, &header);
        current.segments.push(Arrived {
            header,
            lists,
            data: nal.rbsp,
            parts,
        });
        Ok(())
    }

    fn start(&mut self, set: Set, header: &SliceSegmentHeader, pts_secs: f64) -> Result<()> {
        let sps = &*set.sps;
        if self.need_keyframe && !is_irap(header.nal_unit_type) {
            return Ok(());
        }
        // One nobody needs, before the place a seek goes to, is not made at all.
        let needless = is_sub_layer_non_ref(header.nal_unit_type)
            && header.temporal_id >= sps.sps_max_sub_layers_minus1;
        let skips = crate::bitstream::seek_skips_decode(self.reel.floor(), pts_secs);
        if !self.need_keyframe && needless && skips {
            return Ok(());
        }
        if self.engine.as_ref().is_none_or(|engine| !engine.fits(sps)) {
            let rest = self.dpb.flush();
            self.show(rest);
            self.engine = Some(engine_for(sps));
        }
        let (cur, shown) = self.dpb.begin_picture(sps, header)?;
        self.show(shown);
        self.need_keyframe = false;
        let Some(cur) = cur else {
            log::debug!("HEVC: a picture from before the place we began at is left out");
            return Ok(());
        };
        if cur.rps.missing_curr() {
            log::debug!("HEVC: a picture whose others are not there is left out");
            return Ok(());
        }
        self.current = Some(Pending {
            set,
            cur,
            pts_secs,
            segments: Vec::new(),
            header: None,
        });
        Ok(())
    }

    /// All segments of the picture are there: it is made, and those whose turn it is are shown.
    fn finish(&mut self) {
        let Some(pending) = self.current.take() else {
            return;
        };
        let Some(engine) = &mut self.engine else {
            return;
        };
        if pending.segments.is_empty() {
            return;
        }
        let Pending {
            set,
            cur,
            pts_secs,
            segments,
            ..
        } = pending;
        self.number = self.number.wrapping_add(1);
        let number = self.number;
        // The nearest picture is the likest, or the last one, where a sequence begins.
        let nearest = self
            .dpb
            .references()
            .min_by_key(|p| p.poc.abs_diff(cur.poc));
        let spare = nearest.map_or(number.wrapping_sub(1), |p| p.id);
        let sps = Arc::clone(&set.sps);
        engine.begin(
            &self.workers,
            &self.stop,
            Ready {
                number,
                order: cur.poc,
                sps: set.sps,
                pps: set.pps,
                layout: set.layout,
                factors: set.factors,
                segments,
                spare,
            },
        );
        let color = ColorSignal {
            hdr_metadata: self.light.metadata,
            ..sps.color_signal()
        };
        let color = color.or(&self.signal).resolve(sps.guess_color_space());
        let crop = [
            sps.crop_left(),
            sps.crop_top(),
            sps.cropped_width(),
            sps.cropped_height(),
        ];
        self.looks.insert(
            number,
            Looks {
                color: if self.dolby_vision_ipt {
                    color.dolby_vision_ipt()
                } else {
                    color
                },
                crop: crop.map(|v| v as usize),
                depth: depth_of(&sps),
                grain: self.grain.next(cur.no_rasl_output_flag),
                noise: None,
                levels: None,
            },
        );
        if let (Some(agreed), Some(told)) = (&mut self.agreed, self.told.take()) {
            if let Some(right) = engine.agrees(number, &told) {
                agreed[usize::from(!right)] += 1;
            }
        }
        let shown = self.dpb.end_picture(cur, number, pts_secs);
        self.show(shown);
        let used: Vec<u32> = self.dpb.ids_in_use().collect();
        if let Some(engine) = &mut self.engine {
            engine.keep(&used);
        }
        self.looks.retain(|id, _| used.contains(id));
    }

    fn show(&mut self, pictures: Vec<HevcPicture>) {
        for picture in pictures {
            let looks = self.looks.get(&picture.id).cloned();
            let engine = self.engine.as_ref();
            let whole = engine.and_then(|engine| engine.whole(picture.id));
            if let (Some(looks), Some(whole)) = (looks, whole) {
                self.reel.show(whole, looks, picture.pts_secs);
            }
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
    }
}
/// Where the parts of a segment begin in its bytes: its header tells how long each is with the bytes
/// that keep start codes out of it.
fn parts_of(nal: &ParsedNal, header: &SliceSegmentHeader) -> Vec<usize> {
    let first = header.header_bit_size / 8;
    let mut parts = Vec::with_capacity(header.entry_point_offset_minus1.len() + 1);
    parts.push(first);
    let removed = &nal.removed_epb;
    let mut raw = first + nal.epb_count_before(first);
    let mut before = removed.partition_point(|at| *at < raw);
    for long in &header.entry_point_offset_minus1 {
        raw = raw.saturating_add(*long as usize + 1);
        while removed.get(before).is_some_and(|at| *at < raw) {
            before += 1;
        }
        parts.push(raw - before);
    }
    parts
}

impl VideoDecoder for HevcDecoder {
    fn name(&self) -> &str {
        "sw-hevc (veylo)"
    }
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        self.read(packet)?;
        Ok(self.reel.ready(self.ahead))
    }
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        self.finish();
        let rest = self.dpb.flush();
        self.show(rest);
        self.reel.end();
        self.need_keyframe = true;
        Ok(self.reel.ready(0))
    }
    fn reset(&mut self) -> Result<()> {
        self.forget();
        self.reel.set_floor(None);
        Ok(())
    }
    fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
        self.reel.set_floor(floor_secs);
    }
    /// Its pictures are shown like any other.
    fn previews_seeks(&self) -> bool {
        true
    }
}
impl Drop for HevcDecoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
