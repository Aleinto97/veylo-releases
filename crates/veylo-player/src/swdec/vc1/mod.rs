//! VC-1 on the processor, by our own code (SMPTE ST 421): what Blu-ray and HD DVD had beside H.264, and, in
//! its simple and its main profile, Windows Media Video 9.
//!
//! Every picture is made by one thread, several at a time, each of which waits for the lines it needs of
//! others ([`super::bands`]). Nothing here is `unsafe`, and whatever a damaged stream says, a picture always
//! comes to its end.

mod blocks;
mod edges;
mod fields;
mod header;
pub(crate) mod key;
mod lap;
mod looks;
#[cfg(test)]
mod lot;
mod motion;
mod moves;
mod picture;
mod planes;
mod tables;
mod take;
#[cfg(test)]
mod tests;
mod told;
mod transform;
mod woven;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use veylo_base::log;

use super::bands::{Frame, Shape, Shelf};
use super::codes::Bits;
use super::reel::{ahead, threads, Flight, Looks, Reel, Whole};
use super::threads::{Room, Workers};
use super::times::Times;
use crate::bitstream::{rbsp_from_ebsp, ColorSignal};
use crate::{Packet, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo};
use header::{Entry, Front, Headers, Kind, Lines, Picture, Sequence};
use header::{FIELD, FRAME, SEQUENCE, SLICE};
use motion::Far;
use moves::{Light, Lights, Reference};
use picture::{make, shape_of, Own, Part, Plan};

/// The largest picture in samples: twice that of the largest there may be. (A few bytes may claim to be one,
/// and it takes its memory all the same.)
const MOST: usize = 4_096 * 2_304;

/// What is noted of a macroblock for pictures that are shown before its own: how far it goes, or its upper and
/// its lower half; and whether it leads to the other field.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Moved {
    far: [Far; 2],
    other: bool,
}
type Notes = Vec<Moved>;
type Kept = Arc<Frame<u8, Notes>>;

/// Whether that is what a track is called that has it.
pub(crate) fn is_vc1(codec: &VideoCodec) -> bool {
    named(codec, &["vc1", "wvc1", "vc-1", "wmv3"])
}
/// Or one of the simpler profiles: a file has them, and says how large pictures are.
fn is_wmv3(codec: &VideoCodec) -> bool {
    named(codec, &["wmv3"])
}
/// Whether the four bytes a file has of such a stream are those of the standard.
pub(crate) fn is_standard(config: &[u8]) -> bool {
    Headers::of_file([0; 2], config).is_ok()
}
fn named(codec: &VideoCodec, names: &[&str]) -> bool {
    let VideoCodec::Unknown(name) = codec else {
        return false;
    };
    names.contains(&&*name.trim().to_ascii_lowercase())
}

/// Whether the pictures of a stream may have two fields of two moments, by the first headers in `data`.
/// (`None`: it does not say.)
pub(crate) fn has_fields(data: &[u8]) -> Option<bool> {
    let mut headers = Headers::default();
    for unit in units(data, false) {
        if headers.read(&rbsp_from_ebsp(unit)).is_err() || headers.sequence.is_some() {
            break;
        }
    }
    headers.sequence.map(|sequence| sequence.fields)
}

/// How large pictures are, and what a stream says of their colours, by the first of its headers.
pub(crate) fn shape(unit: &[u8]) -> Option<([usize; 2], ColorSignal)> {
    let mut headers = Headers::default();
    headers.read(&rbsp_from_ebsp(unit)).ok()?;
    Some((headers.sequence?.size, headers.signal()))
}

/// The units of a packet, each from the last byte of its start code on. `plain`: what comes before the first
/// one is a frame, whose start code some files leave out.
fn units(data: &[u8], plain: bool) -> Vec<&[u8]> {
    let mut units = Vec::new();
    crate::bitstream::for_each_annexb_nal(data, |unit| units.push(unit));
    let first = units.first().map_or(data.len(), |unit| {
        unit.as_ptr() as usize - data.as_ptr() as usize - 3
    });
    if plain && first > 0 && data[..first].iter().any(|byte| *byte > 0) {
        units.insert(0, &data[..first]);
    }
    units
}

/// Whatever happens to its maker, a picture comes to its end: others wait for its lines.
struct Promise<'a>(&'a Frame<u8, Notes>);
impl Drop for Promise<'_> {
    fn drop(&mut self) {
        self.0.fill([8; 2], Vec::new);
    }
}
/// How many pictures their makers gave up: none should.
#[cfg(test)]
static GIVEN_UP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A frame whose units are coming in, and what holds for it.
struct Pending {
    sequence: Sequence,
    entry: Entry,
    front: Front,
    parts: Vec<Part>,
}
/// What comes of a stream, until a frame of it is whole.
struct Coming {
    headers: Headers,
    pending: Option<Pending>,
    /// In the simple and the main profile what is in the middle is rounded up and down by turns.
    down: bool,
}
impl Coming {
    /// `size`: how large the container says that pictures are, `config`: what it has of the stream.
    fn new(codec: &VideoCodec, size: [usize; 2], config: &[u8]) -> Result<Self> {
        let headers = match is_wmv3(codec) {
            true => Headers::of_file(size, config)
                .map_err(|_| unsupported("of a kind older than the standard"))?,
            false => {
                let mut headers = Headers::default();
                for unit in units(config, false) {
                    // (A stream may bring others later, but one that begins like this has none of use.)
                    let sound = headers.read(&rbsp_from_ebsp(unit)).is_ok();
                    if !sound && unit[0] == SEQUENCE {
                        return Err(unsupported("of a kind the standard has not"));
                    }
                }
                headers
            }
        };
        Ok(Self {
            headers,
            pending: None,
            down: false,
        })
    }
    /// The frames of a packet: these end where packets do.
    fn frames(&mut self, data: &[u8]) -> Vec<Pending> {
        let mut frames = Vec::new();
        if self.headers.sequence.is_some_and(|it| !it.advanced) {
            if self.file_picture(data).is_none() {
                log::debug!("VC-1: the header of a picture is damaged");
            }
            frames.extend(self.pending.take());
            return frames;
        }
        let plain = !data.starts_with(&[0, 0]);
        for (i, unit) in units(data, plain).into_iter().enumerate() {
            let (code, data) = match plain && i == 0 {
                true => (FRAME, unit),
                false => (unit[0], &unit[1..]),
            };
            let sound = match code {
                SLICE | FIELD | FRAME => {
                    if code == FRAME {
                        frames.extend(self.pending.take());
                    }
                    self.part(code, rbsp_from_ebsp(data)).is_some()
                }
                _ => self.headers.read(&rbsp_from_ebsp(unit)).is_ok(),
            };
            if !sound {
                log::debug!("VC-1: a header is damaged");
            }
        }
        frames.extend(self.pending.take());
        frames
    }
    /// One of the parts of a picture: what it says itself first, or a slice.
    fn part(&mut self, code: u8, data: Vec<u8>) -> Option<()> {
        let mut bits = Bits::new(&data);
        if code == FRAME {
            let picture = self.headers.picture(&mut bits).ok()?;
            let at = bits.place();
            return self.begin(picture, data, at);
        }
        let pending = self.pending.as_mut()?;
        if code == FIELD {
            if pending.front.lines != Lines::Fields || pending.parts.len() != 1 {
                return None;
            }
            let picture = self.headers.rest(&mut bits, pending.front, true).ok()?;
            if picture.size != pending.parts[0].picture.size {
                // (A header between the two says something else.)
                return None;
            }
            let at = bits.place();
            pending.parts.push(Part::new(picture, data, at));
            return Some(());
        }
        let row = bits.read(9) as usize;
        if bits.flag() {
            // (What the picture said once more.)
            let front = self.headers.front(&mut bits).ok()?;
            let second = pending.parts.len() > 1;
            self.headers.rest(&mut bits, front, second).ok()?;
        }
        let at = bits.place();
        // (The rows of the second field are counted on from those of the first one.)
        let before = match pending.parts.len() {
            1 => 0,
            _ => pending.parts[0].picture.blocks[1],
        };
        // (The last picture once more has none.)
        let part = (pending.parts.last_mut()).filter(|part| part.picture.kind != Kind::Same)?;
        part.add(row.checked_sub(before)?, &data, at);
        Some(())
    }
    /// A picture of the simple or the main profile. (One that has next to nothing is the last one again.)
    fn file_picture(&mut self, data: &[u8]) -> Option<()> {
        let mut bits = Bits::new(data);
        let picture = match data.len() {
            0 | 1 => self.headers.same(),
            _ => self.headers.picture(&mut bits),
        };
        let mut picture = picture.ok()?;
        self.down = match picture.kind {
            Kind::Own | Kind::Alone => true,
            Kind::After => !self.down,
            Kind::Between | Kind::Same => self.down,
        };
        picture.front.down = self.down;
        if matches!(picture.kind, Kind::Own | Kind::After) {
            self.headers.halved = picture.halved;
        }
        let at = bits.place();
        self.begin(picture, data.to_vec(), at)
    }
    fn begin(&mut self, picture: Picture, data: Vec<u8>, at: usize) -> Option<()> {
        self.pending = Some(Pending {
            sequence: self.headers.sequence?,
            entry: self.headers.entry?,
            front: picture.front,
            parts: vec![Part::new(picture, data, at)],
        });
        Some(())
    }
}
/// A picture that is not shown yet: others that are shown before it may come after it.
struct Later {
    frame: Kept,
    looks: Looks,
}

pub struct Vc1Decoder {
    coming: Coming,
    /// The last two pictures others may be made from, the older one first, and what they are like.
    kept: [Option<Reference>; 2],
    like: Option<Shape>,
    later: Option<Later>,
    times: Times,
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

impl Vc1Decoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        Self::with_threads(track, threads(track.width, track.height))
    }
    fn with_threads(track: &VideoTrackInfo, threads: usize) -> Result<Self> {
        if !is_vc1(&track.codec) {
            return Err(unsupported("is all this decoder makes"));
        }
        let size = [track.width as usize, track.height as usize];
        Ok(Self {
            coming: Coming::new(&track.codec, size, &track.extra_data)?,
            kept: Default::default(),
            like: None,
            later: None,
            times: Times::default(),
            shelf: Arc::default(),
            stop: Arc::default(),
            workers: Workers::new("vc1", threads),
            flight: Flight::default(),
            ahead: ahead(track.fps, threads),
            number: 0,
            reel: Reel::default(),
            track: track.clone(),
        })
    }
    /// Makes a frame that came in.
    fn begin(&mut self, frame: Pending) -> Result<()> {
        let Pending {
            sequence,
            entry,
            front,
            parts,
        } = frame;
        let size = parts[0].picture.size;
        let shape = shape_of(size, sequence.advanced);
        if shape.wide == 0 || shape.high == 0 || shape.wide * shape.high > MOST {
            return Err(unsupported("of that size"));
        }
        if self.like != Some(shape) {
            // (Nothing can be made from pictures of another kind.)
            self.kept = Default::default();
        }
        self.like = Some(shape);
        let kind = front.kinds[0];
        let between = matches!(kind, Kind::Between | Kind::Alone);
        // (One that others are not made from is not the first one either.)
        let needs = match kind {
            Kind::Own => [false; 2],
            Kind::Alone | Kind::After | Kind::Same => [false, true],
            Kind::Between => [true; 2],
        };
        let there = [0, 1].map(|i| self.kept[i].is_some());
        if (0..2).any(|i| needs[i] && !there[i]) {
            log::debug!("VC-1: a picture is left out whose others are not there");
            return Ok(());
        }
        // What each part is made from, and what becomes of that first.
        let mut references = Vec::new();
        let mut own: Lights = Default::default();
        for part in &parts {
            if between {
                references.push(self.kept.clone());
                continue;
            }
            change(self.kept[1].as_mut(), &part.picture, &mut own);
            references.push([self.kept[1].clone(), None]);
        }
        let last = self.kept[1].as_ref();
        if let (Kind::Same, Some(last)) = (kind, last) {
            if last.lights.iter().all(Option::is_none) {
                // (It is there already.)
                let reference = Reference {
                    still: true,
                    ..last.clone()
                };
                let looks = self.looks(&entry, size, front.reduced);
                let frame = Arc::clone(&reference.frame);
                self.keep(reference, Later { frame, looks });
                return Ok(());
            }
        }
        self.number = self.number.wrapping_add(1);
        let rows = shape.high.div_ceil(32) * 2;
        let notes = if between { 0 } else { rows };
        let frame = Arc::new(Frame::new(shape, self.number, notes, &self.shelf));
        let now = Later {
            frame: Arc::clone(&frame),
            looks: self.looks(&entry, size, front.reduced),
        };
        let mut halves = [false; 2];
        for (i, part) in parts.iter().enumerate() {
            halves[front.first ^ i & 1] = part.picture.in_halves();
        }
        let reference = Reference {
            frame: Arc::clone(&frame),
            lines: front.lines,
            lights: own.clone(),
            still: kind == Kind::Same,
            halves,
            distance: front.distance,
            reduced: front.reduced,
        };
        let plan = Plan {
            advanced: sequence.advanced,
            entry,
            marked: sequence.marked,
            parts,
            references,
            first_light: own[front.first].clone(),
        };
        let (made, stop, shelf) = (
            Arc::clone(&frame),
            Arc::clone(&self.stop),
            Arc::clone(&self.shelf),
        );
        self.workers.give(Box::new(move |room: &mut Room| {
            let promise = Promise(&made);
            let sound = catch_unwind(AssertUnwindSafe(|| {
                make(&made, &plan, room.of::<Own>(), &shelf, &stop)
            }));
            match sound {
                Ok(true) => {}
                Ok(false) => log::debug!("VC-1: a picture is damaged"),
                Err(_) => {
                    log::error!("VC-1: a picture was given up");
                    #[cfg(test)]
                    GIVEN_UP.fetch_add(1, Ordering::Relaxed);
                }
            }
            drop(promise);
        }));
        // No more under way than there are threads, and one that waits for the next free one.
        let whole = Arc::clone(&frame) as Arc<dyn Whole>;
        self.flight.begin(whole, self.workers.count() + 1);
        if between {
            self.show(now);
        } else {
            self.keep(reference, now);
        }
        Ok(())
    }
    /// A picture that others may be made from. Those before it are shown now.
    fn keep(&mut self, reference: Reference, picture: Later) {
        self.kept.rotate_left(1);
        self.kept[1] = Some(reference);
        if let Some(last) = self.later.replace(picture) {
            self.show(last);
        }
    }
    fn looks(&self, entry: &Entry, [wide, high]: [usize; 2], reduced: bool) -> Looks {
        let mut signal = self.coming.headers.signal();
        let halved = self.coming.headers.halved;
        if halved[0] != halved[1] {
            // (Shown it is as wide as ever, or as high.)
            signal.sar = Some(if halved[0] { (2, 1) } else { (1, 2) });
        }
        let light = Light::of_shown(entry, reduced);
        Looks {
            color: super::resolve_color(&signal, &self.track, high as u32),
            crop: [0, 0, wide, high],
            depth: [8; 2],
            grain: None,
            noise: None,
            levels: light.map(|light| Arc::new([0, 1].map(|c| *light.of(c)))),
        }
    }
    fn show(&mut self, picture: Later) {
        let time = self.times.take();
        self.reel.show(picture.frame, picture.looks, time);
    }
    fn forget(&mut self) {
        // What is under way comes to its end at once; what comes next is told by another word.
        self.stop.store(true, Ordering::Relaxed);
        self.stop = Arc::default();
        (self.coming.pending, self.later) = (None, None);
        self.times = Times::default();
        self.kept = Default::default();
        self.reel.clear();
    }
}
/// What a picture says of the light of the one it is made from, for good: of both fields, or of one of them.
/// `own`: that of the frame at hand, whose first field may be the one that is meant.
fn change(mut last: Option<&mut Reference>, picture: &Picture, own: &mut Lights) {
    if let Some(last) = last.as_deref_mut() {
        if last.reduced != picture.front.reduced && picture.kind == Kind::After {
            let light = Arc::new(Light::range(last.reduced));
            last.lights = [0; 2].map(|_: usize| Some(Arc::clone(&light)));
            last.reduced = picture.front.reduced;
        }
    }
    for (field, light) in picture.light.into_iter().enumerate() {
        let Some(light) = light else {
            continue;
        };
        let lights = match (&mut last, picture.second && field == picture.front.first) {
            (_, true) => &mut *own,
            (Some(last), false) => &mut last.lights,
            (None, false) => continue,
        };
        let light = Light::new(light);
        lights[field] = Some(Arc::new(match &lights[field] {
            Some(first) => first.then(&light),
            None => light,
        }));
    }
}
fn unsupported(what: &str) -> PlayerError {
    PlayerError::UnsupportedCodec(format!("VC-1 {what}"))
}
impl VideoDecoder for Vc1Decoder {
    fn name(&self) -> &str {
        "sw-vc1 (veylo)"
    }
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        self.times.add(packet.pts_secs);
        for frame in self.coming.frames(&packet.data) {
            self.begin(frame)?;
        }
        self.times.keep(usize::from(self.later.is_some()));
        Ok(self.reel.ready(self.ahead))
    }
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        if let Some(last) = self.later.take() {
            self.show(last);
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
impl Drop for Vc1Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
