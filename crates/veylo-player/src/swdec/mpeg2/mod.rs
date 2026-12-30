//! MPEG-2 and MPEG-1 on the processor, by our own code (ITU-T H.262, and what its clause D.9 says of
//! ISO/IEC 11172-2): the pictures of discs, of television and of old computers, whole ones and those of
//! two fields.
//!
//! Every frame is made by one thread, both of its fields one after the other, several frames at a time,
//! each of which waits for the lines it needs of others ([`super::bands`]). Nothing here is `unsafe`, and
//! whatever a damaged stream says, a frame always comes to its end.

mod blocks;
mod header;
pub(crate) mod key;
mod picture;
mod tables;
#[cfg(test)]
mod tests;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use veylo_base::log;

use super::bands::{Frame, Shelf};
use super::reel::{ahead, threads, Flight, Looks, Reel, Whole};
use super::threads::{Room, Workers};
use crate::bitstream::split_annexb_nals;
use crate::{Packet, PlayerError, Result, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo};
use header::{Headers, Kind, Lines, Picture, Sequence, GROUP, PICTURE, SLICES};
use picture::{make, shape_of, Own, Part, Plan};

/// The largest picture in samples, as for the other formats.
const MOST: usize = 8_192 * 4_352;

/// Whether that is what a track is called that has it.
pub(crate) fn is_mpeg2(codec: &VideoCodec) -> bool {
    let VideoCodec::Unknown(name) = codec else {
        return false;
    };
    ["mpeg2", "mpeg2video", "v_mpeg2", "v_mpeg1"]
        .contains(&name.trim().to_ascii_lowercase().as_str())
}

/// Whether the pictures of a stream may have two fields of two moments, by the first headers in `data`.
/// (`None`: it does not say.)
pub(crate) fn has_fields(data: &[u8]) -> Option<bool> {
    let mut headers = Headers::default();
    let units = split_annexb_nals(data);
    for unit in units.iter().take_while(|unit| !SLICES.contains(&unit[0])) {
        let _ = headers.read(unit);
    }
    headers.sequence.map(|sequence| !sequence.progressive)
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

/// A frame whose slices are coming in.
struct Pending {
    sequence: Sequence,
    parts: Vec<Part>,
    /// See [`Headers::closed`].
    closed: Option<bool>,
    group: u32,
    pts_secs: f64,
}
impl Pending {
    fn picture(&self) -> &Picture {
        &self.parts[0].picture
    }
    /// The other field of its frame may be `next`.
    fn lacks(&self, sequence: &Sequence, next: &Picture) -> bool {
        let [Part { picture, .. }] = &self.parts[..] else {
            return false;
        };
        let (Lines::Field(one), Lines::Field(other)) = (picture.lines, next.lines) else {
            return false;
        };
        let alike = match picture.kind {
            Kind::Own => matches!(next.kind, Kind::Own | Kind::After),
            kind => next.kind == kind,
        };
        one != other && alike && self.sequence.is_like(sequence)
    }
}
/// A picture that is not shown yet: others that are shown before it may come after it.
struct Later {
    frame: Kept,
    looks: Looks,
    pts_secs: f64,
}

pub struct Mpeg2Decoder {
    headers: Headers,
    pending: Option<Pending>,
    /// The last two pictures others may be made from, the older one first, and what they are like.
    kept: [Option<Kept>; 2],
    like: Option<Sequence>,
    later: Option<Later>,
    /// How many groups of pictures began, the one the last frame made is in, and how many frames that
    /// others may be made from it had so far.
    groups: u32,
    group: (u32, u32),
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

impl Mpeg2Decoder {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        Self::with_threads(track, threads(track.width, track.height))
    }
    fn with_threads(track: &VideoTrackInfo, threads: usize) -> Result<Self> {
        if !is_mpeg2(&track.codec) {
            return Err(unsupported("is all this decoder makes"));
        }
        let mut it = Self {
            headers: Headers::default(),
            pending: None,
            kept: Default::default(),
            like: None,
            later: None,
            groups: 0,
            group: (0, 0),
            shelf: Arc::default(),
            stop: Arc::default(),
            workers: Workers::new("mpeg2", threads),
            flight: Flight::default(),
            ahead: ahead(track.fps, threads),
            number: 0,
            reel: Reel::default(),
            track: track.clone(),
        };
        it.config();
        Ok(it)
    }
    /// What the container has of the stream: the headers of its first sequence.
    fn config(&mut self) {
        let config = std::mem::take(&mut self.track.extra_data);
        for unit in split_annexb_nals(&config) {
            let _ = self.headers.read(unit);
        }
        self.track.extra_data = config;
        self.headers.picture = None;
    }
    /// One unit of the stream: what stands behind a start code.
    fn unit(&mut self, unit: &[u8], pts_secs: f64) -> Result<()> {
        let code = unit[0];
        if !SLICES.contains(&code) {
            if code == PICTURE {
                self.over()?;
            }
            self.groups = self.groups.wrapping_add(u32::from(code == GROUP));
            if self.headers.read(unit).is_err() {
                log::debug!("MPEG-2: a header is damaged");
            }
            return Ok(());
        }
        let row = usize::from(code) - 1;
        if let Some((sequence, picture)) = self.headers.ready() {
            // The first slice of a picture. (Its headers are not looked at again.)
            self.headers.picture = None;
            let part = Part {
                picture,
                weights: sequence.weights,
                data: Vec::new(),
                slices: Vec::new(),
            };
            match &mut self.pending {
                Some(pending) if pending.lacks(&sequence, &picture) => pending.parts.push(part),
                _ => {
                    self.begin()?;
                    self.pending = Some(Pending {
                        sequence,
                        parts: vec![part],
                        closed: self.headers.closed,
                        group: self.groups,
                        pts_secs,
                    });
                }
            }
        }
        if let Some(part) = self
            .pending
            .as_mut()
            .and_then(|pending| pending.parts.last_mut())
        {
            let from = part.data.len();
            part.data.extend_from_slice(&unit[1..]);
            part.slices.push((row, from..part.data.len()));
        }
        Ok(())
    }
    /// The slices of a picture are all there. If it is a frame, or both of its fields, it is made.
    fn over(&mut self) -> Result<()> {
        let whole = self.pending.as_ref().is_some_and(|pending| {
            pending.parts.len() > 1 || pending.picture().lines == Lines::All
        });
        if whole {
            self.begin()?;
        }
        Ok(())
    }
    /// Makes the frame that came in, or what there is of it.
    fn begin(&mut self) -> Result<()> {
        let Some(pending) = self.pending.take() else {
            return Ok(());
        };
        let Pending {
            sequence,
            parts,
            closed,
            group,
            pts_secs,
        } = pending;
        if self.group.0 != group {
            self.group = (group, 0);
        }
        let shape = shape_of(&sequence);
        if shape.wide == 0 || shape.high == 0 || shape.wide * shape.high > MOST {
            return Err(unsupported("of that size"));
        }
        if !self.like.is_some_and(|like| like.is_like(&sequence)) {
            // (Nothing can be made from pictures of another kind.)
            self.kept = Default::default();
        }
        self.like = Some(sequence);
        let kind = parts[0].picture.kind;
        let references = match kind {
            Kind::Own | Kind::Rough => [self.kept[1].clone(), None],
            Kind::After if self.kept[1].is_some() => [self.kept[1].clone(), None],
            // The first ones of a group may be made from a picture before it, which is not there after a
            // jump, or, where it says so, was cut away. (Or it says that they need none.)
            Kind::Between
                if self.kept[1].is_some()
                    && (self.kept[0].is_some() || closed == Some(true))
                    && (self.group.1 > 1 || closed != Some(false)) =>
            {
                self.kept.clone()
            }
            _ => {
                log::debug!("MPEG-2: a picture is left out whose others are not there");
                return Ok(());
            }
        };
        self.number = self.number.wrapping_add(1);
        let frame = Arc::new(Frame::new(shape, self.number, 0, &self.shelf));
        let [wide, high] = sequence.size;
        let looks = Looks {
            color: super::resolve_color(&sequence.signal(), &self.track, high as u32),
            crop: [0, 0, wide, high],
            depth: [8; 2],
            grain: None,
            noise: None,
            levels: None,
        };
        let plan = Plan {
            sequence,
            parts,
            references,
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
                Ok(false) => log::debug!("MPEG-2: a picture is damaged"),
                Err(_) => {
                    log::error!("MPEG-2: a picture was given up");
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
            pts_secs,
        };
        if kind == Kind::Between {
            self.show(now);
            return Ok(());
        }
        self.group.1 += 1;
        self.kept.rotate_left(1);
        self.kept[1] = Some(Arc::clone(&now.frame));
        if let Some(last) = self.later.take() {
            self.show(last);
        }
        match sequence.in_order {
            true => self.show(now),
            false => self.later = Some(now),
        }
        Ok(())
    }
    fn show(&mut self, picture: Later) {
        self.reel
            .show(picture.frame, picture.looks, picture.pts_secs);
    }
    fn forget(&mut self) {
        // What is under way comes to its end at once; what comes next is told by another word.
        self.stop.store(true, Ordering::Relaxed);
        self.stop = Arc::default();
        (self.pending, self.later) = (None, None);
        self.kept = Default::default();
        self.headers.picture = None;
        self.reel.clear();
    }
}
fn unsupported(what: &str) -> PlayerError {
    PlayerError::UnsupportedCodec(format!("MPEG-2 {what}"))
}
impl VideoDecoder for Mpeg2Decoder {
    fn name(&self) -> &str {
        "sw-mpeg2 (veylo)"
    }
    fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
        for unit in split_annexb_nals(&packet.data) {
            self.unit(unit, packet.pts_secs)?;
        }
        // (Packets end where pictures do.)
        self.over()?;
        Ok(self.reel.ready(self.ahead))
    }
    fn flush(&mut self) -> Result<Vec<VideoFrame>> {
        self.begin()?;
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
impl Drop for Mpeg2Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
