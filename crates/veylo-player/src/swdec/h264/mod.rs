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
mod inter;
mod intra;
pub(crate) mod key;
mod motion;
mod picture;
mod residual;
mod slice;
mod tables;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;

use super::{below_seek_floor, decode_error, make_frame, Packed};
use crate::bitstream::h264::{
    recovery_frame_cnt, ParsedNal, Pps, SliceHeader, SliceType, Sps, NAL_END_SEQUENCE,
    NAL_END_STREAM, NAL_PPS, NAL_SEI, NAL_SLICE, NAL_SLICE_IDR, NAL_SPS,
};
use crate::bitstream::h264_dpb::{self, CurrentPicture, Dpb, DpbPicture, Part};
use crate::bitstream::{
    packet_nals, ColorSignal, NalHeader, PictureColor, StreamLight, TrackUnits,
};
use crate::{
    Packet, PixelFormat, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo,
};
use frame::{Frame, Rows, Sample, Size};
use picture::{Maker, Picture, Room, Spare};
use residual::Factors;
use slice::{lists_of_pairs, Job, Reference};

/// The largest picture any level allows, in macroblocks (8192 x 4352), and what all that are kept for
/// others may have together (table A-1).
const MOST: u32 = 139_264;
const MOST_KEPT: u32 = 696_320;

fn unsupported(what: &str) -> PlayerError {
    PlayerError::UnsupportedCodec(format!("H.264 {what}"))
}
/// Whether the pictures of a sequence are ones this decoder makes.
fn makes(sps: &Sps) -> Result<()> {
    if sps.chroma_format_idc > 1 {
        return Err(unsupported("whose chroma is not 4:2:0"));
    }
    if sps.bit_depth_luma_minus8 > 6 || sps.bit_depth_chroma_minus8 > 6 {
        return Err(unsupported("of more than 14 bits"));
    }
    if sps.qpprime_y_zero_transform_bypass_flag {
        return Err(unsupported("without a transform"));
    }
    let size = sps.pic_width_in_mbs() * sps.frame_height_in_mbs();
    if size > MOST || size * sps.max_num_ref_frames > MOST_KEPT {
        return Err(unsupported("of that size"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Threads
// ---------------------------------------------------------------------------

type Task = Box<dyn FnOnce(&mut Room) + Send>;

/// The threads that make pictures, in the order they are given.
struct Workers {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    threads: Vec<JoinHandle<()>>,
}
#[derive(Default)]
struct Queue {
    tasks: VecDeque<Task>,
    over: bool,
}
impl Workers {
    fn new(count: usize) -> Self {
        let queue = Arc::<(Mutex<Queue>, Condvar)>::default();
        let work = |queue: Arc<(Mutex<Queue>, Condvar)>| {
            let mut room = Room::default();
            let (queue, changed) = &*queue;
            loop {
                let mut now = queue.lock().unwrap_or_else(PoisonError::into_inner);
                let task = loop {
                    if now.over {
                        return;
                    }
                    if let Some(task) = now.tasks.pop_front() {
                        break task;
                    }
                    now = changed.wait(now).unwrap_or_else(PoisonError::into_inner);
                };
                drop(now);
                task(&mut room);
            }
        };
        let threads = (0..count).filter_map(|i| {
            let queue = Arc::clone(&queue);
            let thread = std::thread::Builder::new().name(format!("h264-{i}"));
            thread.spawn(move || work(queue)).ok()
        });
        Self {
            threads: threads.collect(),
            queue,
        }
    }
    fn give(&self, task: Task) {
        if self.threads.is_empty() {
            // (No thread to be had: then here.)
            return task(&mut Room::default());
        }
        let (queue, changed) = &*self.queue;
        let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.tasks.push_back(task);
        changed.notify_one();
    }
}
impl Drop for Workers {
    fn drop(&mut self) {
        let (queue, changed) = &*self.queue;
        let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.over = true;
        queue.tasks.clear();
        changed.notify_all();
        drop(queue);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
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
    lists: [Vec<Option<DpbPicture>>; 2],
}

/// Pictures under way and those others are made from.
struct Pictures<S: Sample> {
    size: Size,
    depth: [u32; 2],
    kept: HashMap<u32, Arc<Frame<S>>>,
    /// Those that may not be whole yet, or a field of them, the oldest first.
    flying: VecDeque<(Arc<Frame<S>>, Part)>,
}
impl<S: Sample> Pictures<S> {
    fn new(sps: &Sps) -> Self {
        Self {
            size: size_of(sps),
            depth: depth_of(sps),
            kept: HashMap::new(),
            flying: VecDeque::new(),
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
        spare: Option<(u32, Part)>,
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
        self.flying.push_back((Arc::clone(&frame), part));
        let (depth, sps, stop) = (self.depth, Arc::clone(sps), Arc::clone(stop));
        workers.give(Box::new(move |room| {
            let promise = Promise(&frame, part, depth);
            let make = AssertUnwindSafe(|| {
                let picture = Picture {
                    part,
                    orders,
                    smooth: true,
                };
                Maker::new(&frame, picture, &sps, room, spare, &stop).make(&jobs);
            });
            if catch_unwind(make).is_err() {
                log::error!("H.264: a picture was given up");
                #[cfg(test)]
                GIVEN_UP.fetch_add(1, Ordering::Relaxed);
            }
            drop(promise);
        }));
        // No more under way than there are threads, and one that waits for the next free one.
        while self.flying.len() > workers.threads.len() + 1 {
            if let Some((oldest, part)) = self.flying.pop_front() {
                oldest.wait(part);
            }
        }
        while self
            .flying
            .front()
            .is_some_and(|(frame, part)| frame.whole(*part))
        {
            self.flying.pop_front();
        }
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
fn size_of(sps: &Sps) -> Size {
    Size {
        columns: sps.pic_width_in_mbs() as usize,
        rows: sps.frame_height_in_mbs() as usize,
        planes: if sps.chroma_format_idc == 0 { 1 } else { 3 },
    }
}
/// The bits of a sample, of luma and of chroma.
fn depth_of(sps: &Sps) -> [u32; 2] {
    let luma = 8 + sps.bit_depth_luma_minus8;
    match sps.chroma_format_idc {
        0 => [luma; 2],
        _ => [luma, 8 + sps.bit_depth_chroma_minus8],
    }
}

/// The two kinds.
enum Engine {
    Eight(Pictures<u8>),
    Deep(Pictures<u16>),
}
/// A picture on its way out.
enum Whole {
    Eight(Arc<Frame<u8>>),
    Deep(Arc<Frame<u16>>),
}
impl Engine {
    fn new(sps: &Sps) -> Self {
        if depth_of(sps) == [8; 2] {
            Self::Eight(Pictures::new(sps))
        } else {
            Self::Deep(Pictures::new(sps))
        }
    }
    fn fits(&self, sps: &Sps) -> bool {
        let (size, depth) = match self {
            Self::Eight(p) => (p.size, p.depth),
            Self::Deep(p) => (p.size, p.depth),
        };
        size == size_of(sps) && depth == depth_of(sps)
    }
    fn whole(&self, id: u32) -> Option<Whole> {
        match self {
            Self::Eight(p) => p.kept.get(&id).cloned().map(Whole::Eight),
            Self::Deep(p) => p.kept.get(&id).cloned().map(Whole::Deep),
        }
    }
    fn leave_alone(&self, pictures: &[DpbPicture]) {
        match self {
            Self::Eight(p) => p.leave_alone(pictures),
            Self::Deep(p) => p.leave_alone(pictures),
        }
    }
    fn keep(&mut self, used: &[u32]) {
        match self {
            Self::Eight(p) => p.keep(used),
            Self::Deep(p) => p.keep(used),
        }
    }
}
impl Whole {
    fn ready(&self) -> bool {
        match self {
            Self::Eight(frame) => frame.whole(Part::Whole),
            Self::Deep(frame) => frame.whole(Part::Whole),
        }
    }
}

/// The part that is shown, as the renderer wants it: chroma interleaved, deeper samples with their
/// value in the upper bits. Waits for rows that are not there yet.
fn pack(whole: &Whole, crop: [usize; 4], depth: [u32; 2]) -> Packed {
    let [left, top, wide, high] = crop;
    let bytes = match whole {
        Whole::Eight(_) => 1,
        Whole::Deep(_) => 2,
    };
    let (y_stride, uv_stride) = (wide * bytes, wide.div_ceil(2) * 2 * bytes);
    let mut y_plane = crate::pool::take_plane_writable(y_stride * high);
    let mut uv_plane = crate::pool::take_plane_writable(uv_stride * high.div_ceil(2));
    let rows = y_plane.chunks_exact_mut(y_stride.max(1)).enumerate();
    let pairs = uv_plane.chunks_exact_mut(uv_stride.max(1)).enumerate();
    let (left_c, top_c, wide_c) = (left / 2, top / 2, wide.div_ceil(2));
    match whole {
        Whole::Eight(frame) => {
            for (y, out) in rows {
                out.copy_from_slice(&frame.line(0, top + y)[left..][..wide]);
            }
            for (y, out) in pairs {
                let of = |c: usize| &frame.line(c, top_c + y)[left_c..][..wide_c];
                if frame.size.planes > 1 {
                    super::interleave_row_8(out, of(1), of(2));
                } else {
                    out.fill(0x80);
                }
            }
        }
        Whole::Deep(frame) => {
            let up = depth.map(|depth| 16 - depth);
            for (y, out) in rows {
                let line = &frame.line(0, top + y)[left..][..wide];
                for (out, v) in out.as_chunks_mut::<2>().0.iter_mut().zip(line) {
                    *out = (v << up[0]).to_le_bytes();
                }
            }
            for (y, out) in pairs {
                let of = |c: usize| &frame.line(c, top_c + y)[left_c..][..wide_c];
                if frame.size.planes == 1 {
                    out.as_chunks_mut::<2>().0.fill(0x8000u16.to_le_bytes());
                    continue;
                }
                let both = of(1).iter().zip(of(2));
                for (out, (u, v)) in out.as_chunks_mut::<4>().0.iter_mut().zip(both) {
                    let ([a, b], [c, d]) = ((u << up[1]).to_le_bytes(), (v << up[1]).to_le_bytes());
                    *out = [a, b, c, d];
                }
            }
        }
    }
    Packed {
        format: if bytes == 2 {
            PixelFormat::P010
        } else {
            PixelFormat::Nv12
        },
        y_plane,
        y_stride: y_stride as u32,
        uv_plane,
        uv_stride: uv_stride as u32,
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
}
/// How a picture is to be shown, known when its slices come.
#[derive(Clone, Copy)]
struct Looks {
    color: PictureColor,
    crop: [usize; 4],
    depth: [u32; 2],
}
struct Output {
    whole: Whole,
    looks: Looks,
    pts_secs: f64,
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
    /// The number of the next picture.
    number: u32,
    looks: HashMap<u32, Looks>,
    /// In the order they are shown, until they are whole.
    out: VecDeque<Output>,
    need_keyframe: bool,
    recovery_point: Option<u32>,
    refresh: Option<Refresh>,
    /// Pictures shown before this one lean on what was before the place we began at.
    recovery_order: Option<i32>,
    seek_floor: Option<f64>,
    /// The last one before a seek's target, should nothing come after it.
    held: Option<Output>,
    light: StreamLight,
    signal: ColorSignal,
}

impl H264Decoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        Self::with_threads(track, threads(track))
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
            workers: Workers::new(threads),
            number: 0,
            looks: HashMap::new(),
            out: VecDeque::new(),
            need_keyframe: true,
            recovery_point: None,
            refresh: None,
            recovery_order: None,
            seek_floor: None,
            held: None,
            light: StreamLight::default(),
            signal: ColorSignal::from_track(track),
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
                NAL_SLICE | NAL_SLICE_IDR => match self.slice(raw, packet.pts_secs) {
                    Err(e @ PlayerError::UnsupportedCodec(_)) => return Err(e),
                    Err(e) => log::warn!("dropping corrupt slice: {e}"),
                    Ok(()) => {}
                },
                NAL_SEI => {
                    self.light.take_sei(&raw[1..]);
                    self.recovery_point = recovery_frame_cnt(&raw[1..]).or(self.recovery_point);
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
        let header = SliceHeader::parse(&nal.rbsp, kind.0, kind.1, &sps, &pps)?;
        if header.redundant_pic_cnt > 0 {
            return Ok(());
        }
        let part = Part::of(&header);
        let other = self
            .current
            .as_ref()
            .is_none_or(|current| current.cur.part != part);
        if first == 0 || other {
            self.finish();
            makes(&sps)?;
            if pps.num_slice_groups_minus1 > 0 {
                return Err(unsupported("in slice groups"));
            }
            if matches!(header.slice_type, SliceType::Sp | SliceType::Si) {
                return Err(unsupported("that switches streams"));
            }
            self.start(&sps, &header, pts_secs)?;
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
            lists,
        });
        Ok(())
    }

    fn start(&mut self, sps: &Arc<Sps>, header: &SliceHeader, pts_secs: f64) -> Result<()> {
        let intra = header.slice_type.is_intra();
        let refresh = self.recovery_point.filter(|_| !intra);
        // One nobody needs, before the place a seek goes to, is not made at all.
        let passed = !self.need_keyframe
            && header.nal_ref_idc == 0
            && crate::bitstream::seek_skips_decode(self.seek_floor, pts_secs);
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
            match &mut self.engine {
                Some(Engine::Eight(p)) => p.stand_in(number),
                Some(Engine::Deep(p)) => p.stand_in(number),
                None => {}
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
        let this = (number, &cur);
        match &mut self.engine {
            Some(Engine::Eight(p)) => {
                p.begin(&self.workers, &self.stop, this, &sps, slices, nearest);
            }
            Some(Engine::Deep(p)) => {
                p.begin(&self.workers, &self.stop, this, &sps, slices, nearest);
            }
            None => return,
        }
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
        self.looks.insert(
            number,
            Looks {
                color: color.or(&self.signal).resolve(sps.guess_color_space()),
                crop: crop.map(|v| v as usize),
                depth: depth_of(&sps),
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
            let looks = self.looks.get(&picture.id).copied();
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
            let output = Output {
                whole,
                looks,
                pts_secs,
            };
            if below_seek_floor(self.seek_floor, pts_secs) {
                self.held = Some(output);
                continue;
            }
            self.held = None;
            self.out.push_back(output);
        }
    }

    /// Those that are whole, and as many of the others as are too many to keep.
    fn ready(&mut self, all: bool) -> Vec<VideoFrame> {
        let most = if all { 0 } else { self.workers.threads.len() };
        let mut frames = Vec::new();
        while self.out.front().is_some_and(|o| o.whole.ready()) || self.out.len() > most {
            let Some(output) = self.out.pop_front() else {
                break;
            };
            let Looks { color, crop, depth } = output.looks;
            let packed = pack(&output.whole, crop, depth);
            let (wide, high) = (crop[2] as u32, crop[3] as u32);
            frames.push(make_frame(packed, wide, high, output.pts_secs, color));
        }
        frames
    }

    fn forget(&mut self) {
        // What is under way comes to its end at once; what comes next is told by another word.
        self.stop.store(true, Ordering::Relaxed);
        self.stop = Arc::default();
        self.current = None;
        self.dpb.clear();
        self.engine = None;
        self.looks.clear();
        self.out.clear();
        self.held = None;
        self.need_keyframe = true;
        self.recovery_order = None;
        self.refresh = None;
    }
}
/// As many as there are cores, and no more than what makes up for the memory each picture under way
/// takes. (After a jump all of them are needed, however few pictures a second the film has; and a
/// computer with two weak cores needs both for the film itself. The rest of the player takes little.)
fn threads(track: &VideoTrackInfo) -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let large = u64::from(track.width) * u64::from(track.height) > 1920 * 1088;
    cores.clamp(2, if large { 6 } else { 4 })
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
                other.set_seek_floor(self.seek_floor);
                let mut frames = self.ready(true);
                frames.extend(other.decode(packet)?);
                self.forget();
                self.instead = Some(other);
                Ok(frames)
            }
            Err(e) => Err(e),
            Ok(()) => Ok(self.ready(false)),
        }
    }
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        if let Some(other) = &mut self.instead {
            return other.flush();
        }
        self.finish();
        let rest = self.dpb.flush();
        self.show(rest);
        // A jump past the last picture: this one is all there is to show.
        if self.out.is_empty() {
            self.out.extend(self.held.take());
        }
        let frames = self.ready(true);
        self.need_keyframe = true;
        self.recovery_order = None;
        Ok(frames)
    }
    fn reset(&mut self) -> Result<()> {
        if let Some(other) = &mut self.instead {
            return other.reset();
        }
        self.forget();
        self.seek_floor = None;
        Ok(())
    }
    fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
        self.seek_floor = floor_secs.filter(|f| f.is_finite());
        if let Some(other) = &mut self.instead {
            other.set_seek_floor(floor_secs);
        }
        if self.seek_floor.is_none() {
            self.held = None;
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
