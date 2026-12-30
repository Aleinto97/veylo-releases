//! VP8 on the processor, by our own code (after RFC 6386, "VP8 Data Format and Decoding Guide").
//!
//! What a picture says of its squares is read in the order the pictures come; its coefficients are read
//! and it is made by one thread, several pictures at a time, each of which waits for the lines it needs of
//! others ([`super::bands`]). Nothing here is `unsafe`, and whatever a damaged stream says, a picture
//! always comes to its end.

mod edges;
mod header;
mod intra;
pub(crate) mod key;
mod picture;
mod read;
pub(super) mod tables;
#[cfg(test)]
mod tests;
mod transform;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use veylo_base::log;

use super::bands::{Frame, Shelf};
use super::decode_error;
use super::reel::{ahead, threads, Flight, Looks, Reel, Whole};
use super::threads::{Room, Workers};
use crate::bitstream::ColorSignal;
use crate::{Packet, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo};
use header::State;
use picture::{make, shape_of, Own, Plan};
use read::squares;

/// The largest picture in samples, as for the other formats.
const MOST: usize = 8_192 * 4_352;

/// Whether that is what a track is called that has it.
pub(crate) fn is_vp8(codec: &VideoCodec) -> bool {
    let VideoCodec::Unknown(name) = codec else {
        return false;
    };
    ["vp8", "v_vp8", "vp08"].contains(&name.trim().to_ascii_lowercase().as_str())
}

type Kept = Arc<Frame<u8, ()>>;
/// Whatever happens to its maker, a picture comes to its end: others wait for its lines.
struct Promise<'a>(&'a Frame<u8, ()>);
impl Drop for Promise<'_> {
    fn drop(&mut self) {
        self.0.fill([8; 2], || ());
    }
}
/// How many pictures their makers gave up: none should.
#[cfg(test)]
static GIVEN_UP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub struct Vp8Decoder {
    state: State,
    /// Of which segment each square is.
    map: Vec<u8>,
    /// The last picture, the golden one, and the other one.
    kept: [Option<Kept>; 3],
    shelf: Arc<Shelf<u8>>,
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

impl Vp8Decoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        Self::with_threads(track, threads(track.width, track.height))
    }
    fn with_threads(track: &VideoTrackInfo, threads: usize) -> Result<Self> {
        if !is_vp8(&track.codec) {
            return Err(unsupported("is all this decoder makes"));
        }
        Ok(Self {
            state: State::default(),
            map: Vec::new(),
            kept: Default::default(),
            shelf: Arc::default(),
            stop: Arc::default(),
            workers: Workers::new("vp8", threads),
            flight: Flight::default(),
            ahead: ahead(track.fps, threads),
            number: 0,
            reel: Reel::default(),
            track: track.clone(),
        })
    }
    /// One picture, which is handed back if it is to be shown.
    fn picture(&mut self, data: &[u8]) -> Result<Option<Kept>> {
        let (frame, plan) = plan(
            data,
            &mut self.state,
            &mut self.map,
            &self.kept,
            &self.shelf,
            &mut self.number,
        )?;
        let header = &plan.header;
        let (shown, renewed, copied) = (header.shown, header.renewed, header.copied);
        let (own, stop, shelf) = (
            Arc::clone(&frame),
            Arc::clone(&self.stop),
            Arc::clone(&self.shelf),
        );
        self.workers.give(Box::new(move |room: &mut Room| {
            let promise = Promise(&own);
            let made = catch_unwind(AssertUnwindSafe(|| {
                make(&own, &plan, room.of::<Own>(), &shelf, &stop, true)
            }));
            match made {
                Ok(true) => {}
                Ok(false) => log::debug!("VP8: a picture is damaged"),
                Err(_) => {
                    log::error!("VP8: a picture was given up");
                    #[cfg(test)]
                    GIVEN_UP.fetch_add(1, Ordering::Relaxed);
                }
            }
            drop(promise);
        }));
        // (Section 9.7: the other one first, for the golden one may be what it is then.)
        let [last, golden, other] = &mut self.kept;
        match copied[1] {
            1 => other.clone_from(last),
            2 => other.clone_from(golden),
            _ => {}
        }
        match copied[0] {
            1 => golden.clone_from(last),
            2 => golden.clone_from(other),
            _ => {}
        }
        for (kept, renewed) in self.kept.iter_mut().zip(renewed) {
            if renewed {
                *kept = Some(Arc::clone(&frame));
            }
        }
        // No more under way than there are threads, and one that waits for the next free one.
        let whole = Arc::clone(&frame) as Arc<dyn Whole>;
        self.flight.begin(whole, self.workers.count() + 1);
        Ok(shown.then_some(frame))
    }
    fn forget(&mut self) {
        // What is under way comes to its end at once; what comes next is told by another word.
        self.stop.store(true, Ordering::Relaxed);
        self.stop = Arc::default();
        self.state = State::default();
        self.kept = Default::default();
        self.reel.clear();
    }
}
/// Reads what a picture says of its squares, and gathers all that it is made from.
fn plan(
    data: &[u8],
    state: &mut State,
    map: &mut Vec<u8>,
    kept: &[Option<Kept>; 3],
    shelf: &Arc<Shelf<u8>>,
    number: &mut u32,
) -> Result<(Kept, Plan)> {
    let (header, mut bits, odds, first) = header::read(data, state)?;
    if state.size[0] * state.size[1] > MOST {
        *state = State::default();
        return Err(unsupported("of that size"));
    }
    if !header.key && kept.iter().any(Option::is_none) {
        return Err(decode_error("VP8: a picture whose others are not there"));
    }
    let shape = shape_of(state.size);
    let (columns, rows) = (shape.wide / 16, shape.high / 16);
    map.resize(columns * rows, 0);
    let mut all = Vec::with_capacity(map.len());
    squares(&mut bits, &header, &odds, columns, map, &mut all);
    // The sizes of all parts but the last, and then these.
    let sizes = 3 * (header.parts - 1);
    let mut at = first + sizes;
    let end = data.len();
    let parts = (0..header.parts).map(|i| {
        let size = data.get(first + 3 * i..first + 3 * i + 3);
        let size = match size {
            Some([a, b, c]) if i + 1 < header.parts => u32::from_le_bytes([*a, *b, *c, 0]) as usize,
            _ => end,
        };
        let part = at.min(end)..(at + size).min(end);
        at = part.end;
        part
    });
    let parts = parts.collect();
    *number = number.wrapping_add(1);
    let frame = Arc::new(Frame::new(shape, *number, 0, shelf));
    let references = match header.key {
        true => Default::default(),
        false => kept.clone(),
    };
    let plan = Plan {
        header,
        odds: Box::new(odds.coefficients),
        squares: all,
        data: data.to_vec(),
        parts,
        references,
    };
    Ok((frame, plan))
}
fn unsupported(what: &str) -> PlayerError {
    PlayerError::UnsupportedCodec(format!("VP8 {what}"))
}
impl VideoDecoder for Vp8Decoder {
    fn name(&self) -> &str {
        "sw-vp8 (veylo)"
    }
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        match self.picture(&packet.data) {
            Ok(Some(frame)) => {
                let [wide, high] = self.state.size;
                let signal = ColorSignal::default();
                let looks = Looks {
                    color: super::resolve_color(&signal, &self.track, high as u32),
                    crop: [0, 0, wide, high],
                    depth: [8; 2],
                    grain: None,
                    noise: None,
                    levels: None,
                };
                self.reel.show(frame, looks, packet.pts_secs);
            }
            Ok(None) => {}
            Err(e @ PlayerError::UnsupportedCodec(_)) => return Err(e),
            Err(e) => log::debug!("VP8: a picture is left out: {e}"),
        }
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
impl Drop for Vp8Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
