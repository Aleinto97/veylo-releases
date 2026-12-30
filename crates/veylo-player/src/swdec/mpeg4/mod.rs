//! MPEG-4 Visual on the processor, by our own code (ISO/IEC 14496-2, Advanced Simple Profile): what DivX and
//! Xvid made of films, and cameras and telephones of what they saw.
//!
//! Every picture is made by one thread, several at a time, each of which waits for the lines it needs of
//! others ([`super::bands`]). Nothing here is `unsafe`, and whatever a damaged stream says, a picture always
//! comes to its end.

mod blocks;
mod header;
pub(crate) mod key;
mod made;
mod motion;
mod picture;
mod quarter;
mod tables;
#[cfg(test)]
mod tests;
mod told;
mod warp;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::bands::{Frame, Shape, Shelf};
use super::reel::{ahead, threads, Flight, Looks, Reel, Whole};
use super::threads::{Room, Workers};
use crate::bitstream::split_annexb_nals;
use crate::{Packet, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo};
use header::{Headers, Kind, Picture, LAYERS, PICTURE};
use picture::{make, shape_of, Own, Plan};
use told::Moved;

/// The largest picture in samples: four times that of the largest films there are in it. (A few bytes may
/// claim to be one, and it takes its memory all the same.)
const MOST: usize = 4_096 * 2_304;

/// Whether that is what a track is called that has it.
pub(crate) fn is_mpeg4(codec: &VideoCodec) -> bool {
    let VideoCodec::Unknown(name) = codec else {
        return false;
    };
    let name = name.trim().to_ascii_lowercase();
    [
        "mpeg4",
        "v_mpeg4/iso/asp",
        "v_mpeg4/iso/sp",
        "v_mpeg4/iso/ap",
        "mp4v",
    ]
    .contains(&&*name)
}

/// Whether the pictures of a stream may have two fields of two moments, by the first headers in `data`.
/// (`None`: it does not say.)
pub(crate) fn has_fields(data: &[u8]) -> Option<bool> {
    let mut headers = Headers::default();
    let units = split_annexb_nals(data);
    for unit in units.iter().take_while(|unit| unit[0] != PICTURE) {
        let _ = headers.read(unit);
    }
    headers.layer.map(|layer| layer.interlaced)
}

type Kept = Arc<Frame<u8, Vec<Moved>>>;
/// Whatever happens to its maker, a picture comes to its end: others wait for its lines.
struct Promise<'a>(&'a Frame<u8, Vec<Moved>>);
impl Drop for Promise<'_> {
    fn drop(&mut self) {
        self.0.fill([8; 2], Vec::new);
    }
}
/// How many pictures their makers gave up: none should.
#[cfg(test)]
static GIVEN_UP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A picture that is not shown yet: others that are shown before it may come after it.
struct Later {
    frame: Kept,
    looks: Looks,
    /// It is the last one again, which need not be shown twice unless others come between.
    again: bool,
}

/// When pictures are shown. Where packets have the times of their own pictures, these come in the order they
/// are shown in, and so do their times. Where they have those at which they are read, as in an AVI and in
/// whatever was made of one, the pictures shown one after the other have them one after the other. So
/// either way each takes the smallest of those that are left.
#[derive(Default)]
struct Times {
    waiting: Vec<f64>,
    /// A packet had two pictures (that was how an AVI could have pictures that are shown before others that
    /// they are made from): the time of one of them comes with an empty packet later on.
    owed: bool,
    /// The last one, and how far it was from the one before.
    last: Option<f64>,
    step: f64,
}
impl Times {
    fn add(&mut self, time: f64) {
        let at = self.waiting.partition_point(|other| *other <= time);
        self.waiting.insert(at, time);
    }
    fn take(&mut self) -> f64 {
        let time = match self.waiting.is_empty() {
            true => self.last.map_or(0.0, |last| last + self.step),
            false => self.waiting.remove(0),
        };
        if let Some(step) = self.last.map(|last| time - last).filter(|step| *step > 0.0) {
            self.step = step;
        }
        self.last = Some(time);
        time
    }
    /// No more than so many pictures wait for theirs: those of others that never came are nobody's.
    fn keep(&mut self, pictures: usize) {
        let more = self.waiting.len().saturating_sub(pictures);
        self.waiting.drain(..more);
    }
}

pub struct Mpeg4Decoder {
    headers: Headers,
    /// The last two pictures others may be made from, the older one first, when they are shown, and what
    /// they are like.
    kept: [Option<Kept>; 2],
    when: [i64; 2],
    like: Option<Shape>,
    /// The newer one is the older one again.
    same: bool,
    /// How long a picture is shown, by the first one between two others.
    each: Option<i64>,
    later: Option<Later>,
    times: Times,
    /// Pictures came that are shown before others that came before them.
    turned: bool,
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

impl Mpeg4Decoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        Self::with_threads(track, threads(track.width, track.height))
    }
    fn with_threads(track: &VideoTrackInfo, threads: usize) -> Result<Self> {
        if !is_mpeg4(&track.codec) {
            return Err(unsupported("is all this decoder makes"));
        }
        let mut headers = Headers::new([track.width as usize, track.height as usize]);
        for unit in split_annexb_nals(&track.extra_data) {
            let _ = headers.read(unit);
        }
        Ok(Self {
            headers,
            kept: Default::default(),
            when: [0; 2],
            like: None,
            same: false,
            each: None,
            later: None,
            times: Times::default(),
            turned: false,
            shelf: Arc::default(),
            stop: Arc::default(),
            workers: Workers::new("mpeg4", threads),
            flight: Flight::default(),
            ahead: ahead(track.fps, threads),
            number: 0,
            reel: Reel::default(),
            track: track.clone(),
        })
    }
    /// A picture: what stands behind its start code. `pts_secs`: the time of its packet, which is gone when
    /// one had it.
    fn picture(&mut self, data: &[u8], pts_secs: &mut Option<f64>) -> Result<()> {
        let Ok(picture) = self.headers.picture(data) else {
            log::debug!("MPEG-4: the header of a picture is damaged");
            // (No other one has its time.)
            *pts_secs = None;
            return Ok(());
        };
        if picture.empty && (self.times.owed || picture.kind == Kind::Between) {
            // (It stands for one that came with another.)
            return Ok(());
        }
        // The first one in a packet has its time, unless that is owed to another one.
        match pts_secs.take() {
            Some(time) => {
                self.times.add(time);
                self.times.owed = false;
            }
            None => self.times.owed = true,
        }
        let Some(layer) = self.headers.layer else {
            return Ok(());
        };
        if picture.empty {
            self.again(picture.time);
            return Ok(());
        }
        let habits = self.headers.writer.habits();
        let shape = shape_of(&layer, habits);
        if shape.wide == 0 || shape.high == 0 || shape.wide * shape.high > MOST {
            return Err(unsupported("of that size"));
        }
        if self.like != Some(shape) {
            // (Nothing can be made from pictures of another kind.)
            self.kept = Default::default();
        }
        self.like = Some(shape);
        let references = match picture.kind {
            Kind::Own => [self.kept[1].clone(), None],
            Kind::After | Kind::Warped if self.kept[1].is_some() => [self.kept[1].clone(), None],
            Kind::Between if self.kept.iter().all(Option::is_some) => self.kept.clone(),
            _ => {
                log::debug!("MPEG-4: a picture is left out whose others are not there");
                return Ok(());
            }
        };
        let between = picture.kind == Kind::Between;
        let apart = match between {
            true => self.apart(&picture),
            false => [[1, 2], [2, 4]],
        };
        self.number = self.number.wrapping_add(1);
        let notes = if between { 0 } else { layer.blocks()[1] };
        let frame = Arc::new(Frame::new(shape, self.number, notes, &self.shelf));
        let looks = self.looks();
        let plan = Plan {
            layer,
            picture,
            habits,
            data: data.to_vec(),
            references,
            apart,
            same: self.same,
        };
        let (own, stop, shelf) = (
            Arc::clone(&frame),
            Arc::clone(&self.stop),
            Arc::clone(&self.shelf),
        );
        self.workers.give(Box::new(move |room: &mut Room| {
            let promise = Promise(&own);
            let made = catch_unwind(AssertUnwindSafe(|| {
                make(&own, &plan, room.of::<Own>(), &shelf, &stop)
            }));
            match made {
                Ok(true) => {}
                Ok(false) => log::debug!("MPEG-4: a picture is damaged"),
                Err(_) => {
                    log::error!("MPEG-4: a picture was given up");
                    #[cfg(test)]
                    GIVEN_UP.fetch_add(1, Ordering::Relaxed);
                }
            }
            drop(promise);
        }));
        // No more under way than there are threads, and one that waits for the next free one.
        let whole = Arc::clone(&frame) as Arc<dyn Whole>;
        self.flight.begin(whole, self.workers.count() + 1);
        let now = Later {
            frame,
            looks,
            again: false,
        };
        if between {
            self.turned = true;
            if let Some(later) = &mut self.later {
                later.again = false;
            }
            self.show(now);
        } else {
            self.keep(now, picture.time);
        }
        Ok(())
    }
    /// How far a picture between two others is from these.
    fn apart(&mut self, picture: &Picture) -> [[i32; 2]; 2] {
        let [first, second] = self.when;
        let (here, whole) = (picture.time - first, second - first);
        if !(0 < here && here < whole && whole < 1 << 18) {
            log::debug!("MPEG-4: a picture between two others has no time between theirs");
            return [[1, 2], [2, 4]];
        }
        let each = *self.each.get_or_insert(here);
        let number = |time: i64| (2 * time + each).div_euclid(2 * each);
        let [here_, whole_] = [picture.time, second].map(|v| 2 * (number(v) - number(first)));
        let fields = match here_ > 1 && here_ < whole_ {
            true => [here_ as i32, whole_ as i32],
            false => [2, 4],
        };
        [[here as i32, whole as i32], fields]
    }
    /// A picture that others may be made from. Those before it are shown now.
    fn keep(&mut self, picture: Later, time: i64) {
        self.kept.rotate_left(1);
        self.kept[1] = Some(Arc::clone(&picture.frame));
        self.when = [self.when[1], time];
        self.same = picture.again;
        if let Some(last) = self.later.take().filter(|last| !last.again) {
            self.show(last);
        }
        let in_order = self.headers.layer.and_then(|layer| layer.in_order);
        if in_order == Some(true) && !self.turned {
            if !picture.again {
                self.show(picture);
            }
        } else {
            self.later = Some(picture);
        }
    }
    /// The last picture once more, at another time.
    fn again(&mut self, time: i64) {
        let Some(frame) = self.kept[1].clone() else {
            return;
        };
        let looks = self.looks();
        let picture = Later {
            frame,
            looks,
            again: true,
        };
        self.keep(picture, time);
    }
    fn looks(&self) -> Looks {
        let [wide, high] = self.headers.layer.map_or([0; 2], |layer| layer.size);
        Looks {
            color: super::resolve_color(&self.headers.signal(), &self.track, high as u32),
            crop: [0, 0, wide, high],
            depth: [8; 2],
            grain: None,
            noise: None,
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
        self.later = None;
        self.times = Times::default();
        self.kept = Default::default();
        self.same = false;
        self.headers.last = None;
        self.reel.clear();
    }
}
fn unsupported(what: &str) -> PlayerError {
    PlayerError::UnsupportedCodec(format!("MPEG-4 {what}"))
}
impl VideoDecoder for Mpeg4Decoder {
    fn name(&self) -> &str {
        "sw-mpeg4 (veylo)"
    }
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        let mut time = Some(packet.pts_secs);
        for unit in split_annexb_nals(&packet.data) {
            if unit[0] == PICTURE {
                self.picture(&unit[1..], &mut time)?;
                continue;
            }
            if LAYERS.contains(&unit[0]) {
                self.each = None;
            }
            if self.headers.read(unit).is_err() {
                log::debug!("MPEG-4: a header is damaged");
            }
        }
        if let Some(time) = time.filter(|_| self.times.owed) {
            self.times.add(time);
            self.times.owed = false;
        }
        self.times.keep(usize::from(self.later.is_some()));
        Ok(self.reel.ready(self.ahead))
    }
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        if let Some(last) = self.later.take().filter(|last| !last.again) {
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
impl Drop for Mpeg4Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
