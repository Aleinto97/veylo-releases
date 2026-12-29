//! AV1 on the processor, by our own code (after the "AV1 Bitstream & Decoding Process Specification",
//! version 1.0.0 with its errata): pictures of 8, 10 and 12 bits with chroma of any size or none, all
//! three profiles.
//!
//! Every picture is made by one thread, several at a time. First it reads all of its bits: for that it
//! waits for what those pictures tell that it goes by ([`told`]). Then it makes the picture, and waits
//! for the lines it needs of others ([`super::bands`]). Nothing here is `unsafe` but the call of what
//! is made for one kind of processor, and whatever a damaged stream says, a picture always comes to
//! its end.

mod coefficients;
mod edges;
mod field;
mod filters;
mod finish;
mod inter;
mod intra;
mod mix;
mod moves;
mod odds;
mod picture;
mod read;
mod restore;
mod ringing;
mod scan;
mod sizes;
mod symbol;
mod tables;
#[cfg(test)]
mod tests;
mod told;
mod transform;
mod warp;
mod wider;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::bands::{Frame, Sample, Shelf};
use super::decode_error;
use super::noise::Noise;
use super::reel::{ahead, threads, Flight, Looks, Reel, Whole};
use super::threads::{Room, Workers};
use crate::bitstream::av1::*;
use crate::bitstream::{self, PictureColor, StreamLight};
use crate::{Packet, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo};
use picture::{shape_of, Own, Plan, Reference};
use told::Told;

/// The largest picture in samples: as large as those of films made to be looked around in, or as any
/// level of the format allows where a program has little memory to itself. (Eight may be kept.)
const MOST: u64 = if cfg!(target_pointer_width = "64") {
    8_192 * 8_704
} else {
    8_192 * 4_352
};

/// A picture that is kept, of samples with one byte or with two.
#[derive(Clone)]
enum Kept {
    Small(Arc<Frame<u8, ()>>),
    Deep(Arc<Frame<u16, ()>>),
}
trait Kind: ringing::Rung + inter::Between {
    fn keep(frame: Arc<Frame<Self, ()>>) -> Kept;
    fn kept_in(kept: &Kept) -> Option<&Arc<Frame<Self, ()>>>;
}
impl Kind for u8 {
    fn keep(frame: Arc<Frame<Self, ()>>) -> Kept {
        Kept::Small(frame)
    }
    fn kept_in(kept: &Kept) -> Option<&Arc<Frame<Self, ()>>> {
        match kept {
            Kept::Small(frame) => Some(frame),
            Kept::Deep(_) => None,
        }
    }
}
impl Kind for u16 {
    fn keep(frame: Arc<Frame<Self, ()>>) -> Kept {
        Kept::Deep(frame)
    }
    fn kept_in(kept: &Kept) -> Option<&Arc<Frame<Self, ()>>> {
        match kept {
            Kept::Deep(frame) => Some(frame),
            Kept::Small(_) => None,
        }
    }
}
impl Kept {
    fn whole(&self) -> Arc<dyn Whole> {
        match self {
            Self::Small(frame) => Arc::clone(frame) as Arc<dyn Whole>,
            Self::Deep(frame) => Arc::clone(frame) as Arc<dyn Whole>,
        }
    }
}
/// One of the eight pictures that others may be made from.
#[derive(Clone)]
struct Slot {
    kept: Kept,
    looks: Looks,
    told: Arc<Told>,
    /// Its samples across and down.
    size: [u32; 2],
}

/// Whatever happens to its maker, a picture comes to its end: others wait for its lines, and for what
/// it tells.
struct Promise<'a, S: Sample>(&'a Frame<S, ()>, &'a Told, u32);
impl<S: Sample> Drop for Promise<'_, S> {
    fn drop(&mut self) {
        self.1.end();
        self.0.fill([self.2; 2], || ());
    }
}
/// How many pictures their makers gave up: none should.
#[cfg(test)]
static GIVEN_UP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A picture whose tiles are coming in.
struct Pending {
    header: Av1FrameHeader,
    data: Vec<u8>,
    tiles: Vec<std::ops::Range<usize>>,
}

pub struct Av1Decoder {
    parser: Av1Parser,
    /// The headers that came with the file, and whether they are still to be read.
    config: Vec<u8>,
    config_waits: bool,
    pending: Option<Pending>,
    slots: [Option<Slot>; 8],
    light: StreamLight,
    small: Arc<Shelf<u8>>,
    deep: Arc<Shelf<u16>>,
    // (Before the threads, so that they are told to stop before they are waited for.)
    stop: Arc<AtomicBool>,
    workers: Workers,
    flight: Flight,
    /// How many pictures may wait to be shown while they are made.
    ahead: usize,
    /// The number of the next picture.
    number: u32,
    /// A key picture went in since the beginning or the last jump.
    begun: bool,
    /// The last packet, if it was passed over on the way to the place that was asked for: should there
    /// be no more, its picture is the last there is to show.
    passed: Option<Packet>,
    reel: Reel,
    track: VideoTrackInfo,
}

impl Av1Decoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        Self::with_threads(track, threads(track.width, track.height))
    }
    fn with_threads(track: &VideoTrackInfo, threads: usize) -> Result<Self> {
        if track.codec != VideoCodec::Av1 {
            return Err(unsupported("is all this decoder makes"));
        }
        // (Four bytes of a record, and then what stands at the beginning of the stream.)
        let config = match track.extra_data.as_slice() {
            [m, _, _, _, obus @ ..] if m & 0x80 != 0 => obus.to_vec(),
            _ => Vec::new(),
        };
        Ok(Self {
            parser: Av1Parser::new(),
            config_waits: !config.is_empty(),
            config,
            pending: None,
            slots: Default::default(),
            light: StreamLight::default(),
            small: Arc::default(),
            deep: Arc::default(),
            stop: Arc::default(),
            workers: Workers::new("av1", threads),
            flight: Flight::default(),
            ahead: ahead(track.fps, threads),
            number: 0,
            begun: false,
            passed: None,
            reel: Reel::default(),
            track: track.clone(),
        })
    }

    /// Whether nothing would come of a packet after a jump: it lies well before the place that is
    /// asked for, and nothing is made from its pictures.
    fn passes(&self, packet: &Packet) -> bool {
        self.begun
            && !self.config_waits
            && bitstream::seek_skips_decode(self.reel.floor(), packet.pts_secs)
            && (self.parser.seq.as_ref())
                .is_some_and(|seq| temporal_unit_is_disposable(seq, &packet.data))
    }
    fn read(&mut self, packet: &Packet) -> Result<()> {
        self.passed = None;
        if self.passes(packet) {
            self.passed = Some(packet.clone());
            return Ok(());
        }
        self.make(packet)
    }
    fn make(&mut self, packet: &Packet) -> Result<()> {
        self.begun |= packet.is_keyframe;
        if std::mem::take(&mut self.config_waits) {
            let config = std::mem::take(&mut self.config);
            if let Err(e) = self.units(&config, &mut None) {
                log::debug!("AV1: what came with the file is left out: {e}");
            }
            self.config = config;
        }
        // Of several pictures in a packet that are to be seen, which only layers have, the last one is
        // what it shows.
        let mut shown = None;
        let result = self.units(&packet.data, &mut shown);
        if let Some(slot) = shown {
            self.reel
                .show(slot.kept.whole(), slot.looks, packet.pts_secs);
        }
        match result {
            Err(e @ PlayerError::UnsupportedCodec(_)) => Err(e),
            Err(e) => {
                log::debug!("AV1: a picture is left out: {e}");
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }
    /// The units of a packet, one after the other. (What is wrong with one is said in the end.)
    fn units(&mut self, data: &[u8], shown: &mut Option<Slot>) -> Result<()> {
        let mut rest = data;
        let mut result = Ok(());
        while !rest.is_empty() {
            let (obu, long) = parse_obu(rest)?;
            rest = &rest[long.min(rest.len())..];
            let layer = [obu.temporal_id, obu.spatial_id];
            let wanted = |seq: &Av1SequenceHeader| seq.in_operating_point(layer[0], layer[1]);
            if obu.has_extension && !self.parser.seq.as_ref().is_none_or(wanted) {
                continue;
            }
            match self.unit(&obu) {
                Ok(slot) => *shown = slot.or(shown.take()),
                Err(e @ PlayerError::UnsupportedCodec(_)) => return Err(e),
                Err(e) => result = Err(e),
            }
        }
        result
    }
    /// One of them. Hands back a picture that is to be shown.
    fn unit(&mut self, obu: &Obu) -> Result<Option<Slot>> {
        match obu.obu_type {
            OBU_SEQUENCE_HEADER => {
                self.parser.set_sequence_header(obu.payload)?;
            }
            OBU_TEMPORAL_DELIMITER => self.pending = None,
            OBU_METADATA => self.light.take_av1(obu.payload)?,
            OBU_FRAME_HEADER | OBU_FRAME => {
                if obu.obu_type == OBU_FRAME_HEADER && self.pending.is_some() {
                    // (The same once more.)
                    return Ok(None);
                }
                self.pending = None;
                let header =
                    (self.parser).parse_frame_header(obu.payload, obu.temporal_id, obu.spatial_id)?;
                if header.show_existing_frame {
                    return self.again(&header).map(Some);
                }
                let at = header.header_bytes.min(obu.payload.len());
                self.pending = Some(Pending {
                    header,
                    data: Vec::new(),
                    tiles: Vec::new(),
                });
                if obu.obu_type == OBU_FRAME {
                    return self.tiles(&obu.payload[at..]);
                }
            }
            OBU_TILE_GROUP => return self.tiles(obu.payload),
            _ => {}
        }
        Ok(None)
    }
    /// Some tiles of the picture that is coming in; with the last ones it is made.
    fn tiles(&mut self, data: &[u8]) -> Result<Option<Slot>> {
        let Some(pending) = &mut self.pending else {
            return Err(decode_error("AV1: tiles without a picture"));
        };
        let group = Av1TileGroup::parse(data, &pending.header);
        let last = group.as_ref().map_or(true, |group| group.is_last(&pending.header));
        if let Ok(group) = &group {
            let first = pending.data.len();
            pending.tiles.resize(group.tg_start as usize, 0..0);
            for tile in &group.tiles {
                pending.tiles.push(first + tile.offset..first + tile.offset + tile.size);
            }
            pending.data.extend_from_slice(data);
        }
        if !last {
            return Ok(None);
        }
        let made = self.picture();
        group?;
        made
    }
    /// A picture that is there already is shown again.
    fn again(&mut self, header: &Av1FrameHeader) -> Result<Slot> {
        let slot = self.slots[usize::from(header.frame_to_show_map_idx) & 7].clone();
        self.parser.finish_frame(header);
        if header.is_keyframe() {
            // (And all others are made from it from here on.)
            self.slots = std::array::from_fn(|_| slot.clone());
        }
        let mut slot =
            slot.ok_or_else(|| decode_error("AV1: to show a picture that is not there"))?;
        slot.looks = self.looks(header, slot.size)?;
        Ok(slot)
    }
    /// The picture whose tiles are all there, which is handed back if it is to be shown.
    fn picture(&mut self) -> Result<Option<Slot>> {
        let Some(Pending {
            header,
            data,
            tiles,
        }) = self.pending.take()
        else {
            return Ok(None);
        };
        let (shown, flags) = (header.show_frame, header.refresh_frame_flags);
        self.parser.finish_frame(&header);
        let made = self.begin_any(header, data, tiles);
        // (Of one that cannot be made nothing is left, and what was there is not what others mean.)
        let slot = made.as_ref().ok();
        for (i, place) in self.slots.iter_mut().enumerate() {
            if flags >> i & 1 == 1 {
                *place = slot.cloned();
            }
        }
        made.map(|slot| shown.then_some(slot))
    }
    fn begin_any(
        &mut self,
        header: Av1FrameHeader,
        data: Vec<u8>,
        tiles: Vec<std::ops::Range<usize>>,
    ) -> Result<Slot> {
        let size = [header.upscaled_width, header.frame_height];
        if u64::from(size[0]) * u64::from(size[1]) > MOST {
            return Err(unsupported("of that size"));
        }
        let looks = self.looks(&header, size)?;
        let told = Arc::new(Told::new(&header));
        self.number = self.number.wrapping_add(1);
        let kept = if looks.depth[0] == 8 {
            let shelf = Arc::clone(&self.small);
            self.begin::<u8>(header, data, tiles, &told, shelf)?
        } else {
            let shelf = Arc::clone(&self.deep);
            self.begin::<u16>(header, data, tiles, &told, shelf)?
        };
        Ok(Slot {
            kept,
            looks,
            told,
            size,
        })
    }
    fn begin<S: Kind>(
        &mut self,
        header: Av1FrameHeader,
        data: Vec<u8>,
        tiles: Vec<std::ops::Range<usize>>,
        told: &Arc<Told>,
        shelf: Arc<Shelf<S>>,
    ) -> Result<Kept> {
        let sequence = self.parser.seq.clone();
        let sequence = Arc::new(sequence.ok_or_else(|| decode_error("AV1: no sequence"))?);
        let shape = shape_of(&header, &sequence);
        let mut references = [const { None }; 7];
        let mut others = [const { None }; 7];
        let mut sizes = [[0; 2]; 7];
        if !header.is_intra() {
            for (i, slot) in header.ref_frame_idx.into_iter().enumerate() {
                let slot = self.slots[usize::from(slot) & 7].as_ref();
                let frame = slot.and_then(|slot| S::kept_in(&slot.kept)).cloned();
                let reference = frame.and_then(|frame| Reference::new(frame, &header, shape));
                let (Some(slot), Some(reference)) = (slot, reference) else {
                    return Err(decode_error("AV1: a picture whose others are not there"));
                };
                references[i] = Some(reference);
                others[i] = Some(Arc::clone(&slot.told));
                sizes[i] = slot.size;
            }
        } else if header.primary_ref_frame != PRIMARY_REF_NONE {
            // (One of itself alone may still go by the odds of another.)
            let i = usize::from(header.primary_ref_frame).min(6);
            let slot = self.slots[usize::from(header.ref_frame_idx[i]) & 7].as_ref();
            others[i] = slot.map(|slot| Arc::clone(&slot.told));
        }
        let frame = Arc::new(Frame::<S, ()>::new(shape, self.number, 0, &shelf));
        let depth = u32::from(sequence.color.bit_depth);
        let plan = Plan {
            header,
            sequence,
            data,
            tiles,
            references,
            others,
            sizes,
            told: Arc::clone(told),
        };
        let (own, stop) = (Arc::clone(&frame), Arc::clone(&self.stop));
        self.workers.give(Box::new(move |room: &mut Room| {
            let promise = Promise(&*own, &plan.told, depth);
            let made = catch_unwind(AssertUnwindSafe(|| {
                picture::make::<S>(&own, &plan, room.of::<Own<S>>(), &shelf, &stop)
            }));
            match made {
                Ok(true) => {}
                Ok(false) => log::debug!("AV1: a picture is damaged"),
                Err(_) => {
                    log::error!("AV1: a picture was given up");
                    #[cfg(test)]
                    GIVEN_UP.fetch_add(1, Ordering::Relaxed);
                }
            }
            drop(promise);
        }));
        // No more under way than there are threads, and one that waits for the next free one.
        let whole = Arc::clone(&frame) as Arc<dyn Whole>;
        self.flight.begin(whole, self.workers.count() + 1);
        Ok(S::keep(frame))
    }
    /// How a picture is to be shown.
    fn looks(&self, header: &Av1FrameHeader, size: [u32; 2]) -> Result<Looks> {
        let sequence = (self.parser.seq.as_ref()).ok_or_else(|| decode_error("AV1: no sequence"))?;
        let color = &sequence.color;
        let depth = u32::from(color.bit_depth);
        let halved = [color.subsampling_x, color.subsampling_y].map(u32::from);
        // (A matrix of none: its planes are green, blue and red.)
        let same = color.matrix_coefficients == 0;
        let planes = (color.num_planes(), halved);
        Ok(Looks {
            color: self.color_of(sequence, size[1]),
            crop: [0, 0, size[0] as usize, size[1] as usize],
            depth: [depth; 2],
            grain: None,
            noise: Noise::new(&header.film_grain, depth, planes, same).map(Arc::new),
        })
    }
    fn color_of(&self, sequence: &Av1SequenceHeader, high: u32) -> PictureColor {
        let mut signal = sequence.color.color_signal();
        signal.hdr_metadata = self.light.metadata;
        super::resolve_color(&signal, &self.track, high)
    }

    fn forget(&mut self) {
        // What is under way comes to its end at once; what comes next is told by another word.
        self.stop.store(true, Ordering::Relaxed);
        self.stop = Arc::default();
        self.parser.reset();
        self.config_waits = !self.config.is_empty();
        self.pending = None;
        self.slots = Default::default();
        self.begun = false;
        self.passed = None;
        self.reel.clear();
    }
}
fn unsupported(what: &str) -> PlayerError {
    PlayerError::UnsupportedCodec(format!("AV1 {what}"))
}
impl VideoDecoder for Av1Decoder {
    fn name(&self) -> &str {
        "sw-av1 (veylo)"
    }
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        self.read(packet)?;
        Ok(self.reel.ready(self.ahead))
    }
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        if let Some(last) = self.passed.take() {
            self.make(&last)?;
        }
        self.reel.end();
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
impl Drop for Av1Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
