//! VP9 on the processor, by our own code (after the "VP9 Bitstream & Decoding Process
//! Specification", version 0.7): pictures of 8, 10 and 12 bits with chroma of any size, all four
//! profiles.
//!
//! Every picture is made by one thread, several at a time. First it reads all of its bits: that goes one
//! picture after the other, for the odds of its symbols go by those of the picture before it, but
//! whoever waits for his turn reads some of its tiles ([`super::threads::Relay`]). Then it makes the
//! picture, and waits for the lines it needs of others ([`super::bands`]). Nothing here is
//! `unsafe` but the call of what is made for one kind of processor, and whatever a damaged stream
//! says, a picture always comes to its end.

mod edges;
mod intra;
pub(crate) mod key;
mod motion;
mod odds;
mod picture;
mod read;
mod scan;
pub(super) mod tables;
#[cfg(test)]
mod tests;
mod transform;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use veylo_base::log;

use super::bands::{Frame, Sample, Shelf};
use super::decode_error;
use super::reel::{ahead, threads, Flight, Looks, Reel, Whole};
use super::threads::{Relay, Room, Workers};
use crate::bitstream::vp9::{
    split_vp9_superframe, Vp9ColorConfig, Vp9FrameHeader, Vp9Parser, Vp9RefPool, Vp9RefSlot,
};
use crate::bitstream::PictureColor;
use crate::{Packet, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo};
use edges::Smoothed;
use picture::{make, shape_of, Own, Plan, Reference};
use read::Reader;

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
trait Kind: Smoothed {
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
#[derive(Clone)]
struct Slot {
    kept: Kept,
    looks: Looks,
}

/// Whatever happens to its maker, a picture comes to its end: others wait for its lines.
struct Promise<'a, S: Sample>(&'a Frame<S, ()>, u32);
impl<S: Sample> Drop for Promise<'_, S> {
    fn drop(&mut self) {
        self.0.fill([self.1; 2], || ());
    }
}
/// How many pictures their makers gave up: none should.
#[cfg(test)]
static GIVEN_UP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub struct Vp9Decoder {
    parser: Vp9Parser,
    /// What the headers ask of the pictures that are kept, and these.
    pool: Vp9RefPool,
    slots: [Option<Slot>; 8],
    /// The last one that was made.
    last: Option<Kept>,
    /// Pictures are read one after the other, so many until now.
    relay: Arc<Relay<Box<Reader>>>,
    turns: u64,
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
    reel: Reel,
    track: VideoTrackInfo,
}

impl Vp9Decoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        Self::with_threads(track, threads(track.width, track.height))
    }
    fn with_threads(track: &VideoTrackInfo, threads: usize) -> Result<Self> {
        if track.codec != VideoCodec::Vp9 {
            return Err(unsupported("is all this decoder makes"));
        }
        Ok(Self {
            parser: Vp9Parser::new(),
            pool: Vp9RefPool::new(),
            slots: Default::default(),
            last: None,
            relay: Arc::default(),
            turns: 0,
            small: Arc::default(),
            deep: Arc::default(),
            stop: Arc::default(),
            workers: Workers::new("vp9", threads),
            flight: Flight::default(),
            ahead: ahead(track.fps, threads),
            number: 0,
            reel: Reel::default(),
            track: track.clone(),
        })
    }

    fn read(&mut self, packet: &Packet) -> Result<()> {
        // Of several pictures in a packet the last one that is to be seen is what it shows: the
        // others are there for it, or are the same at a smaller size.
        let mut shown = None;
        let mut result = Ok(());
        for data in split_vp9_superframe(&packet.data) {
            match self.picture(data) {
                Ok(slot) => shown = slot.or(shown),
                Err(e @ PlayerError::UnsupportedCodec(_)) => return Err(e),
                Err(e) => result = Err(e),
            }
        }
        if let Some(slot) = shown {
            self.reel
                .show(slot.kept.whole(), slot.looks, packet.pts_secs);
        }
        if let Err(e) = result {
            log::debug!("VP9: a picture is left out: {e}");
        }
        Ok(())
    }
    /// One picture, which is handed back if it is to be shown.
    fn picture(&mut self, data: &[u8]) -> Result<Option<Slot>> {
        let header = self.parser.parse(data, &self.pool)?;
        if header.show_existing_frame {
            let slot = self.slots[usize::from(header.frame_to_show_map_idx) & 7].clone();
            return slot
                .map(Some)
                .ok_or_else(|| decode_error("VP9: to show a picture that is not there"));
        }
        let size = u64::from(header.width) * u64::from(header.height);
        if size > MOST {
            return Err(unsupported("of that size"));
        }
        if !self.pool.has_references(&header) {
            return Err(decode_error("VP9: a picture whose others are not there"));
        }
        let shown = header.show_frame;
        let flags = header.refresh_frame_flags;
        let color = header.color;
        let (width, height) = (header.width, header.height);
        self.number = self.number.wrapping_add(1);
        let looks = Looks {
            color: self.color_of(&header),
            crop: [0, 0, width as usize, height as usize],
            depth: [u32::from(color.bit_depth); 2],
            grain: None,
            noise: None,
            levels: None,
        };
        let kept = if color.bit_depth == 8 {
            let shelf = Arc::clone(&self.small);
            self.begin::<u8>(header, data, shelf)?
        } else {
            let shelf = Arc::clone(&self.deep);
            self.begin::<u16>(header, data, shelf)?
        };
        self.last = Some(kept.clone());
        let slot = Slot { kept, looks };
        for (i, place) in self.slots.iter_mut().enumerate() {
            if flags >> i & 1 == 1 {
                *place = Some(slot.clone());
            }
        }
        let Vp9ColorConfig {
            bit_depth,
            color_space,
            color_range,
            subsampling_x,
            subsampling_y,
        } = color;
        self.pool.refresh(
            flags,
            Vp9RefSlot {
                width,
                height,
                bit_depth,
                subsampling_x,
                subsampling_y,
                color_space,
                color_range,
                surface: self.number,
            },
        );
        Ok(shown.then_some(slot))
    }
    fn begin<S: Kind>(
        &mut self,
        header: Vp9FrameHeader,
        data: &[u8],
        shelf: Arc<Shelf<S>>,
    ) -> Result<Kept> {
        let shape = shape_of(&header);
        let mut references = [None, None, None];
        if !header.is_intra() {
            for (reference, slot) in references.iter_mut().zip(header.ref_frame_idx) {
                let slot = self.slots[usize::from(slot) & 7].as_ref();
                let frame = slot.and_then(|slot| S::kept_in(&slot.kept)).cloned();
                *reference = frame.and_then(|frame| Reference::new(frame, shape));
            }
            if references.iter().all(Option::is_none) {
                return Err(decode_error(
                    "VP9: a picture whose others are of no use to it",
                ));
            }
        }
        let frame = Arc::new(Frame::<S, ()>::new(shape, self.number, 0, &shelf));
        let depth = u32::from(header.color.bit_depth);
        let plan = Plan {
            header,
            data: Arc::new(data.to_vec()),
            references,
            spare: self.last.as_ref().and_then(S::kept_in).cloned(),
        };
        let turn = self.relay.turn(self.turns);
        self.turns += 1;
        let (own, stop) = (Arc::clone(&frame), Arc::clone(&self.stop));
        self.workers.give(Box::new(move |room: &mut Room| {
            let promise = Promise(&*own, depth);
            let made = catch_unwind(AssertUnwindSafe(|| {
                make::<S>(&own, &plan, turn, room.of::<Own<S>>(), &shelf, &stop)
            }));
            match made {
                Ok(true) => {}
                Ok(false) => log::debug!("VP9: a picture is damaged"),
                Err(_) => {
                    log::error!("VP9: a picture was given up");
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
    fn color_of(&self, header: &Vp9FrameHeader) -> PictureColor {
        super::resolve_color(&header.color.color_signal(), &self.track, header.height)
    }

    fn forget(&mut self) {
        // What is under way comes to its end at once; what comes next is told by another word.
        self.stop.store(true, Ordering::Relaxed);
        self.stop = Arc::default();
        self.parser.reset();
        self.pool.clear();
        self.slots = Default::default();
        self.last = None;
        (self.relay, self.turns) = (Arc::default(), 0);
        self.reel.clear();
    }
}
fn unsupported(what: &str) -> PlayerError {
    PlayerError::UnsupportedCodec(format!("VP9 {what}"))
}
impl VideoDecoder for Vp9Decoder {
    fn name(&self) -> &str {
        "sw-vp9 (veylo)"
    }
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        self.read(packet)?;
        Ok(self.reel.ready(self.ahead))
    }
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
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
impl Drop for Vp9Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
