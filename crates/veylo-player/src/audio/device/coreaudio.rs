//! CoreAudio: an output unit on the device sound goes to, at the rate that is set for it. (Another one would be set
//! for the whole Mac.) The system asks for each piece from a thread of its own that nothing holds up.

use std::ffi::c_void;
use std::ptr::{null, null_mut, NonNull};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::{failed, News, Render, Shape, Tell};
use crate::Result;

/// A name of four letters.
const fn name(letters: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*letters)
}

/// `AudioObjectPropertyAddress`: something that a device (or the system) says of itself.
#[repr(C)]
#[derive(Clone, Copy)]
struct Address {
    what: u32,
    side: u32,
    channel: u32,
}
impl Address {
    const fn of(what: &[u8; 4], side: &[u8; 4]) -> Self {
        Self {
            what: name(what),
            side: name(side),
            channel: 0,
        }
    }
}
const SYSTEM: u32 = 1;
const DEFAULT_OUTPUT: Address = Address::of(b"dOut", b"glob");
const RATE: Address = Address::of(b"nsrt", b"glob");
const ALIVE: Address = Address::of(b"livn", b"glob");
const LATE: Address = Address::of(b"over", b"glob");
const CHANNELS: Address = Address::of(b"slay", b"outp");
const FRAMES: Address = Address::of(b"fsiz", b"glob");
const FRAMES_ALLOWED: Address = Address::of(b"fsz#", b"glob");
const LATENCY: Address = Address::of(b"ltnc", b"outp");
const STREAMS: Address = Address::of(b"stm#", b"outp");
const STREAM_LATENCY: Address = Address::of(b"ltnc", b"glob");

type Listener = unsafe extern "C" fn(u32, u32, *const Address, *mut c_void) -> i32;
#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyDataSize(
        of: u32,
        what: *const Address,
        more: u32,
        with: *const c_void,
        size: *mut u32,
    ) -> i32;
    fn AudioObjectGetPropertyData(
        of: u32,
        what: *const Address,
        more: u32,
        with: *const c_void,
        size: *mut u32,
        into: *mut c_void,
    ) -> i32;
    fn AudioObjectSetPropertyData(
        of: u32,
        what: *const Address,
        more: u32,
        with: *const c_void,
        size: u32,
        from: *const c_void,
    ) -> i32;
    fn AudioObjectAddPropertyListener(
        of: u32,
        what: *const Address,
        listener: Listener,
        with: *mut c_void,
    ) -> i32;
    fn AudioObjectRemovePropertyListener(
        of: u32,
        what: *const Address,
        listener: Listener,
        with: *mut c_void,
    ) -> i32;
}
/// `AudioComponentDescription`.
#[repr(C)]
struct Description {
    kind: u32,
    which: u32,
    maker: u32,
    flags: u32,
    mask: u32,
}
/// The output unit that plays on the device it is told (`kAudioUnitSubType_HALOutput`).
const OUTPUT: Description = Description {
    kind: name(b"auou"),
    which: name(b"ahal"),
    maker: name(b"appl"),
    flags: 0,
    mask: 0,
};
/// `AudioStreamBasicDescription`.
#[repr(C)]
struct Format {
    rate: f64,
    kind: u32,
    flags: u32,
    bytes_a_packet: u32,
    frames_a_packet: u32,
    bytes_a_frame: u32,
    channels: u32,
    bits: u32,
    nothing: u32,
}
/// The beginning of an `AudioTimeStamp`: how many samples were played, and by the Mac's clock when these will be.
#[repr(C)]
struct Moment {
    sample: f64,
    at: u64,
    rest: [u64; 6],
}
/// `AudioBufferList`, of one where the channels lie one after the other.
#[repr(C)]
struct Buffers {
    many: u32,
    first: Buffer,
}
#[repr(C)]
struct Buffer {
    channels: u32,
    bytes: u32,
    data: *mut c_void,
}
type Ask =
    unsafe extern "C" fn(*mut c_void, *mut u32, *const Moment, u32, u32, *mut Buffers) -> i32;
/// `AURenderCallbackStruct`.
#[repr(C)]
struct Callback {
    ask: Ask,
    with: *mut c_void,
}
type Unit = *mut c_void;
#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioComponentFindNext(after: *mut c_void, what: *const Description) -> *mut c_void;
    fn AudioComponentInstanceNew(of: *mut c_void, made: *mut Unit) -> i32;
    fn AudioComponentInstanceDispose(unit: Unit) -> i32;
    fn AudioUnitSetProperty(
        unit: Unit,
        what: u32,
        side: u32,
        bus: u32,
        from: *const c_void,
        size: u32,
    ) -> i32;
    fn AudioUnitInitialize(unit: Unit) -> i32;
    fn AudioUnitUninitialize(unit: Unit) -> i32;
    fn AudioOutputUnitStart(unit: Unit) -> i32;
    fn AudioOutputUnitStop(unit: Unit) -> i32;
}
const UNIT_FORMAT: u32 = 8;
const UNIT_MOST_FRAMES: u32 = 14;
const UNIT_CALLBACK: u32 = 23;
const UNIT_DEVICE: u32 = 2000;
const WHOLE: u32 = 0;
const INPUT: u32 = 1;
extern "C" {
    fn mach_absolute_time() -> u64;
    fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
}

/// A call that could not do it says why in four letters, or by a number.
fn check(doing: &str, said: i32) -> Result<()> {
    if said == 0 {
        return Ok(());
    }
    let letters = said.to_be_bytes();
    let is_text = letters.iter().all(|b| (32..127).contains(b));
    match is_text {
        true => Err(failed(doing, String::from_utf8_lossy(&letters))),
        false => Err(failed(doing, said)),
    }
}
/// What `of` says of itself: a number (or several) of this kind.
fn ask<T: Copy + Default>(of: u32, what: Address) -> Result<T> {
    let (mut value, mut size) = (T::default(), size_of::<T>() as u32);
    // SAFETY: a place as large as it is told, for numbers of which any bits are valid (`T` is one of these).
    let said = unsafe {
        AudioObjectGetPropertyData(of, &what, 0, null(), &mut size, (&raw mut value).cast())
    };
    check("asking the device", said)?;
    Ok(value)
}
/// The same where it says any number of them.
fn ask_all(of: u32, what: Address) -> Result<Vec<u64>> {
    let mut size = 0;
    // SAFETY: a place for a number.
    let said = unsafe { AudioObjectGetPropertyDataSize(of, &what, 0, null(), &mut size) };
    check("asking the device", said)?;
    // (As large numbers, so that whatever comes lies as it should.)
    let mut all = vec![0; (size as usize).div_ceil(8)];
    // SAFETY: a place as large as it is told.
    let said = unsafe {
        AudioObjectGetPropertyData(of, &what, 0, null(), &mut size, all.as_mut_ptr().cast())
    };
    check("asking the device", said)?;
    all.truncate((size as usize).div_ceil(8));
    Ok(all)
}
/// The channels of all its streams together: a list of buffers, each with its count, a size and an address.
fn channels(device: u32) -> Result<u16> {
    let all = ask_all(device, CHANNELS)?;
    let many = all.first().map_or(0, |v| *v as u32 as usize);
    let each = all.iter().skip(1).step_by(2).take(many);
    Ok(each.map(|v| *v as u32).sum::<u32>().min(64) as u16)
}

pub(super) struct Device {
    number: u32,
    own: Shape,
}
impl Device {
    pub fn now() -> Result<Self> {
        let number = ask::<u32>(SYSTEM, DEFAULT_OUTPUT)?;
        if number == 0 {
            return Err(failed("asking for the default device", "there is none"));
        }
        let rate = ask::<f64>(number, RATE)?;
        let own = Shape {
            channels: channels(number)?,
            rate: rate.round() as u32,
        };
        Ok(Self { number, own })
    }
    /// (Who comes back has another number.)
    pub fn id(&self) -> Option<String> {
        Some(self.number.to_string())
    }
    /// (Fewer channels than it has go to its first ones.)
    pub fn shapes(&self, wanted: Shape) -> Vec<Shape> {
        let has = self.own.channels;
        let channels = match wanted.channels {
            wanted if wanted <= has => wanted,
            _ => has.min(2),
        };
        let rate = self.own.rate;
        let shape = (channels > 0 && rate > 0).then_some(Shape { channels, rate });
        shape.into_iter().collect()
    }

    pub fn open(&self, shape: Shape, render: Render, tell: Tell) -> Result<Stream> {
        let mut stream = Stream {
            unit: null_mut(),
            source: null_mut(),
            heard: Vec::new(),
        };
        // SAFETY: a whole description, then what was found by it, and a place for the unit.
        unsafe {
            let component = AudioComponentFindNext(null_mut(), &OUTPUT);
            if component.is_null() {
                return Err(failed("opening the device", "the Mac has no output unit"));
            }
            let said = AudioComponentInstanceNew(component, &mut stream.unit);
            check("making the output unit", said)?;
        }
        let bytes = 4 * u32::from(shape.channels);
        let format = Format {
            rate: f64::from(shape.rate),
            kind: name(b"lpcm"),
            // (Floats, without anything between them.)
            flags: 1 | 8,
            bytes_a_packet: bytes,
            frames_a_packet: 1,
            bytes_a_frame: bytes,
            channels: u32::from(shape.channels),
            bits: 32,
            nothing: 0,
        };
        stream.set("choosing the device", UNIT_DEVICE, WHOLE, &self.number)?;
        stream.set("setting the format", UNIT_FORMAT, INPUT, &format)?;
        let frames = self.set_frames();
        // (It may ask for more when it is short of time; the system does not expect less than this.)
        let most = frames.max(4096);
        stream.set("setting the most frames", UNIT_MOST_FRAMES, WHOLE, &most)?;
        let source = Source {
            render,
            channels: usize::from(shape.channels),
            latency: self.latency(shape),
            tick: tick(),
        };
        stream.source = Box::into_raw(Box::new(source));
        let callback = Callback {
            ask: play,
            with: stream.source.cast(),
        };
        stream.set(
            "setting where sound comes from",
            UNIT_CALLBACK,
            INPUT,
            &callback,
        )?;
        // SAFETY: a unit that was set up.
        check("opening the device", unsafe {
            AudioUnitInitialize(stream.unit)
        })?;
        // (Where nobody says when something changes, it is looked every now and then all the same.)
        let changed = |news: fn() -> News, tell: &Tell| {
            let tell = Arc::clone(tell);
            move || tell(news())
        };
        stream.heard = [
            Heard::begin(SYSTEM, DEFAULT_OUTPUT, changed(|| News::Changed, &tell)),
            Heard::begin(self.number, RATE, changed(|| News::Changed, &tell)),
            Heard::begin(self.number, ALIVE, changed(|| News::Gone, &tell)),
            Heard::begin(self.number, LATE, changed(|| News::Late, &tell)),
        ]
        .into_iter()
        .flatten()
        .collect();
        Ok(stream)
    }
    /// Has it ask for about 21 milliseconds at a time (at 48 kHz), or as near to that as it can; and says what it is.
    fn set_frames(&self) -> u32 {
        let [least, most] = ask::<[f64; 2]>(self.number, FRAMES_ALLOWED).unwrap_or([0.0; 2]);
        if least > 0.0 && most >= least {
            let frames = 1024.0_f64.clamp(least, most) as u32;
            // SAFETY: a number, and its size. (Where it does not take it, it stays as it is.)
            unsafe {
                AudioObjectSetPropertyData(
                    self.number,
                    &FRAMES,
                    0,
                    null(),
                    4,
                    (&raw const frames).cast(),
                );
            }
        }
        ask(self.number, FRAMES).unwrap_or(512)
    }
    /// Seconds from when it takes a sample until that is heard: what its hardware takes, and its first stream.
    fn latency(&self, shape: Shape) -> f64 {
        let device: u32 = ask(self.number, LATENCY).unwrap_or(0);
        let streams = ask_all(self.number, STREAMS).unwrap_or_default();
        let stream = streams.first().map(|v| *v as u32);
        let stream: u32 = stream
            .and_then(|v| ask(v, STREAM_LATENCY).ok())
            .unwrap_or(0);
        (f64::from(device) + f64::from(stream)) / f64::from(shape.rate)
    }
}

/// What the system's thread asks for sound.
struct Source {
    render: Render,
    channels: usize,
    latency: f64,
    /// Seconds in one step of the Mac's clock.
    tick: f64,
}
fn tick() -> f64 {
    let mut parts = [0; 2];
    // SAFETY: a place for two numbers.
    unsafe { mach_timebase_info(&mut parts) };
    f64::from(parts[0]) / f64::from(parts[1].max(1)) * 1e-9
}
unsafe extern "C" fn play(
    with: *mut c_void,
    _: *mut u32,
    moment: *const Moment,
    _: u32,
    frames: u32,
    buffers: *mut Buffers,
) -> i32 {
    // SAFETY: `with` is the source the unit was given, which outlives it, and which nobody else looks at while it
    // plays; and what the system hands over is there while we are asked. Its one buffer has as many bytes as it says.
    unsafe {
        let source = &mut *with.cast::<Source>();
        let first = &(*buffers).first;
        if (*buffers).many == 0 || first.data.is_null() {
            return 0;
        }
        let there = first.bytes as usize / size_of::<f32>();
        let many = (frames as usize * source.channels).min(there);
        let sound = std::slice::from_raw_parts_mut(first.data.cast::<f32>(), many);
        // (`rest` begins with a rate and ends with what of all this is valid: the time by the clock is the second.)
        let is_told = !moment.is_null() && (*moment).rest[5] as u32 & 2 != 0;
        let until = match is_told {
            true => (*moment).at.saturating_sub(mach_absolute_time()) as f64 * source.tick,
            false => frames as f64 / 48_000.0,
        };
        (source.render)(sound, (until + source.latency).min(2.0));
    }
    0
}

pub(super) struct Stream {
    unit: Unit,
    source: *mut Source,
    heard: Vec<Heard>,
}
impl Stream {
    /// Tells the unit something that is of the kind it wants there.
    fn set<T>(&self, doing: &str, what: u32, side: u32, value: &T) -> Result<()> {
        let (from, size) = ((&raw const *value).cast(), size_of::<T>() as u32);
        // SAFETY: a unit, and a value of that size.
        check(doing, unsafe {
            AudioUnitSetProperty(self.unit, what, side, 0, from, size)
        })
    }
    pub fn play(&self) -> Result<()> {
        // SAFETY: a unit that is ready.
        check("starting the device", unsafe {
            AudioOutputUnitStart(self.unit)
        })
    }
    pub fn pause(&self) -> Result<()> {
        // SAFETY: as above.
        check("stopping the device", unsafe {
            AudioOutputUnitStop(self.unit)
        })
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.heard.clear();
        // SAFETY: what is there of it was made above. Once the unit is gone nobody asks for sound any more, and the
        // source can go, too.
        unsafe {
            if !self.unit.is_null() {
                AudioOutputUnitStop(self.unit);
                AudioUnitUninitialize(self.unit);
                AudioComponentInstanceDispose(self.unit);
            }
            if let Some(source) = NonNull::new(self.source) {
                drop(Box::from_raw(source.as_ptr()));
            }
        }
    }
}

/// Everybody who wants to hear of a change, by number: the system is given only the number, so that it does no harm
/// when it tells somebody who has just gone.
type Waiting = Vec<(usize, Arc<dyn Fn() + Send + Sync>)>;
static WAITING: Mutex<Waiting> = Mutex::new(Vec::new());
/// As long as this is there, somebody is told whenever `of` changes in that.
struct Heard {
    of: u32,
    what: Address,
    number: usize,
}
impl Heard {
    fn begin(of: u32, what: Address, tell: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.push((number, Arc::new(tell)));
        drop(waiting);
        let heard = Self { of, what, number };
        // SAFETY: a function that takes what it is given for a number.
        let said =
            unsafe { AudioObjectAddPropertyListener(of, &what, changed, number as *mut c_void) };
        (said == 0).then_some(heard)
    }
}
impl Drop for Heard {
    fn drop(&mut self) {
        // SAFETY: as it was added. (Where it was not, nothing happens.)
        unsafe {
            AudioObjectRemovePropertyListener(
                self.of,
                &self.what,
                changed,
                self.number as *mut c_void,
            );
        }
        let mut waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.retain(|(number, _)| *number != self.number);
    }
}
unsafe extern "C" fn changed(_: u32, _: u32, _: *const Address, with: *mut c_void) -> i32 {
    let waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
    let one = waiting.iter().find(|(number, _)| *number == with as usize);
    let tell = one.map(|(_, tell)| Arc::clone(tell));
    drop(waiting);
    if let Some(tell) = tell {
        tell();
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_lies_where_the_mac_has_it() {
        assert_eq!((size_of::<Format>(), size_of::<Moment>()), (40, 64));
        assert_eq!((size_of::<Buffers>(), size_of::<Address>()), (24, 12));
        assert_eq!(std::mem::offset_of!(Buffers, first), 8);
        assert_eq!(std::mem::offset_of!(Moment, rest), 16);
        assert_eq!(name(b"dOut"), 0x644f_7574);
        let said = check("trying", 0x21646576).unwrap_err().to_string();
        assert!(said.contains("trying: !dev"), "{said}");
    }

    #[test]
    fn fewer_channels_than_it_has_are_no_trouble_and_more_become_two() {
        let device = |channels| Device {
            number: 1,
            own: Shape {
                channels,
                rate: 96_000,
            },
        };
        let shapes = |has, channels| {
            let shapes = device(has).shapes(Shape {
                channels,
                rate: 48_000,
            });
            shapes
                .iter()
                .map(|shape| (shape.channels, shape.rate))
                .collect::<Vec<_>>()
        };
        assert_eq!(shapes(8, 2), [(2, 96_000)]);
        assert_eq!(shapes(8, 6), [(6, 96_000)]);
        assert_eq!(shapes(2, 6), [(2, 96_000)]);
        assert_eq!(shapes(1, 2), [(1, 96_000)]);
        assert_eq!(shapes(0, 2), []);
    }

    #[test]
    fn who_has_gone_is_not_told() {
        let told = Arc::new(AtomicUsize::new(0));
        let heard = {
            let told = Arc::clone(&told);
            Heard::begin(SYSTEM, DEFAULT_OUTPUT, move || {
                told.fetch_add(1, Ordering::Relaxed);
            })
        };
        let heard = heard.expect("the Mac says when it changes");
        let number = heard.number as *mut c_void;
        // SAFETY: called as the system does.
        unsafe { changed(SYSTEM, 1, &DEFAULT_OUTPUT, number) };
        drop(heard);
        // SAFETY: as above.
        unsafe { changed(SYSTEM, 1, &DEFAULT_OUTPUT, number) };
        assert_eq!(told.load(Ordering::Relaxed), 1);
    }
}
