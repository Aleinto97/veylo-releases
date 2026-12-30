//! WASAPI, shared with whatever else plays, and in the very shape the system mixes in: so nothing converts it on its
//! way.
//!
//! The thread of a stream does everything with the system's objects itself. The device wakes it up for each piece,
//! about every ten milliseconds.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use veylo_base::com::{check, Failed, Guid, Held, Kind, Unknown, UNKNOWN};
use veylo_base::log;

use super::{failed, News, Render, Shape, Tell, AHEAD};
use crate::Result;

type Handle = *mut c_void;
#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, how: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(
        class: *const Guid,
        outer: *mut c_void,
        context: u32,
        kind: *const Guid,
        made: *mut *mut c_void,
    ) -> i32;
    fn CoTaskMemFree(memory: *mut c_void);
}
#[link(name = "kernel32")]
extern "system" {
    fn CreateEventW(who: *const c_void, by_hand: i32, is_set: i32, name: *const u16) -> Handle;
    fn SetEvent(event: Handle) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
    fn WaitForMultipleObjects(many: u32, these: *const Handle, all: i32, millis: u32) -> u32;
    fn QueryPerformanceCounter(now: *mut i64) -> i32;
    fn QueryPerformanceFrequency(per_second: *mut i64) -> i32;
    fn GetCurrentThread() -> Handle;
    fn SetThreadPriority(thread: Handle, priority: i32) -> i32;
}
#[link(name = "avrt")]
extern "system" {
    fn AvSetMmThreadCharacteristicsW(task: *const u16, index: *mut u32) -> Handle;
}
const FROM_ANY_THREAD: u32 = 0;
const ANYWHERE: u32 = 23;
const TIME_CRITICAL: i32 = 15;
const FOREVER: u32 = u32::MAX;

/// Sound goes out (`eRender`), for the ordinary use of a computer (`eConsole`).
const OUT: i32 = 0;
const ORDINARY: i32 = 0;
const DEVICES: Guid = Guid::new(0xbcde0395_e52f_467c_8e3d_c4579291692e);

/// `IMMDeviceEnumerator`.
struct Devices;
#[repr(C)]
struct DevicesTable {
    base: Unknown,
    all: usize,
    default: unsafe extern "system" fn(*mut c_void, i32, i32, *mut *mut c_void) -> i32,
    named: unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> i32,
    tell: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    tell_no_more: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
}
// SAFETY: the table of `mmdeviceapi.h`, function by function.
unsafe impl Kind for Devices {
    const ID: Guid = Guid::new(0xa95664d2_9614_4f35_a746_de8db63617e6);
    type Table = DevicesTable;
}
/// `IMMDevice`.
struct Output;
#[repr(C)]
struct OutputTable {
    base: Unknown,
    activate: unsafe extern "system" fn(
        *mut c_void,
        *const Guid,
        u32,
        *const c_void,
        *mut *mut c_void,
    ) -> i32,
    properties: usize,
    name: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> i32,
}
// SAFETY: the table of `mmdeviceapi.h`, function by function.
unsafe impl Kind for Output {
    const ID: Guid = Guid::new(0xd666063f_1587_4e43_81f1_b948e807363f);
    type Table = OutputTable;
}
/// `IAudioClient`.
struct Client;
#[repr(C)]
struct ClientTable {
    base: Unknown,
    begin: unsafe extern "system" fn(
        *mut c_void,
        i32,
        u32,
        i64,
        i64,
        *const Format,
        *const Guid,
    ) -> i32,
    size: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    latency: unsafe extern "system" fn(*mut c_void, *mut i64) -> i32,
    waiting: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    takes: usize,
    mix: unsafe extern "system" fn(*mut c_void, *mut *mut Format) -> i32,
    period: usize,
    start: unsafe extern "system" fn(*mut c_void) -> i32,
    stop: unsafe extern "system" fn(*mut c_void) -> i32,
    reset: usize,
    wake: unsafe extern "system" fn(*mut c_void, Handle) -> i32,
    part: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32,
}
// SAFETY: the table of `audioclient.h`, function by function.
unsafe impl Kind for Client {
    const ID: Guid = Guid::new(0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);
    type Table = ClientTable;
}
/// `IAudioRenderClient`.
struct Buffer;
#[repr(C)]
struct BufferTable {
    base: Unknown,
    take: unsafe extern "system" fn(*mut c_void, u32, *mut *mut u8) -> i32,
    give: unsafe extern "system" fn(*mut c_void, u32, u32) -> i32,
}
// SAFETY: the table of `audioclient.h`, function by function.
unsafe impl Kind for Buffer {
    const ID: Guid = Guid::new(0xf294acfc_3146_4483_a7bf_addca7c260e2);
    type Table = BufferTable;
}
/// `IAudioClock`.
struct Clock;
#[repr(C)]
struct ClockTable {
    base: Unknown,
    per_second: unsafe extern "system" fn(*mut c_void, *mut u64) -> i32,
    place: unsafe extern "system" fn(*mut c_void, *mut u64, *mut u64) -> i32,
}
// SAFETY: the table of `audioclient.h`, function by function.
unsafe impl Kind for Clock {
    const ID: Guid = Guid::new(0xcd63314f_3fba_4a1b_812c_ef96358728e7);
    type Table = ClockTable;
}

/// `WAVEFORMATEXTENSIBLE`.
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Format {
    tag: u16,
    channels: u16,
    rate: u32,
    bytes_a_second: u32,
    bytes_a_frame: u16,
    bits: u16,
    more: u16,
    // (From here on only where there is as much more.)
    bits_used: u16,
    speakers: u32,
    kind: Guid,
}
const EXTENSIBLE: u16 = 0xfffe;
const FLOATS: Guid = Guid::new(0x00000003_0000_0010_8000_00aa00389b71);
impl Format {
    /// 32-bit floats. `speakers`: which channel belongs to which.
    fn of(shape: Shape, speakers: u32) -> Self {
        let bytes_a_frame = 4 * shape.channels;
        Self {
            tag: EXTENSIBLE,
            channels: shape.channels,
            rate: shape.rate,
            bytes_a_second: u32::from(bytes_a_frame) * shape.rate,
            bytes_a_frame,
            bits: 32,
            more: 22,
            bits_used: 32,
            speakers,
            kind: FLOATS,
        }
    }
}
const SHARED: i32 = 0;
/// The device wakes us up; and its volume is not kept for the next time.
const WAKE: u32 = 0x4_0000;
/// The system makes of it what the device needs.
const CONVERT: u32 = 0x8000_0000 | 0x800_0000;
/// The device was taken away, its service ended, or it was set to something else.
const GONE: [i32; 3] = [
    0x8889_0004_u32 as i32,
    0x8889_0010_u32 as i32,
    0x8889_0026_u32 as i32,
];

/// That this thread may use the system's objects.
struct Objects(bool);
impl Objects {
    fn begin() -> Self {
        // SAFETY: nothing is asked of it. (Where the thread is set up in another way already, that does as well.)
        Self(unsafe { CoInitializeEx(null_mut(), FROM_ANY_THREAD) } >= 0)
    }
}
impl Drop for Objects {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: it was begun by this very thread, and every object is given back by now.
            unsafe { CoUninitialize() }
        }
    }
}
fn doing(what: &'static str) -> impl Fn(Failed) -> crate::PlayerError {
    move |e| failed(what, e)
}
fn devices() -> Result<Held<Devices>> {
    let mut made = null_mut();
    // SAFETY: the name of what makes it, that of its kind, and a place for it.
    let devices = unsafe {
        let said = CoCreateInstance(&DEVICES, null_mut(), ANYWHERE, &Devices::ID, &mut made);
        Held::<Devices>::made(said, made)
    };
    devices.map_err(doing("asking for the sound devices"))
}
/// The device sound goes to (or the one of this name).
fn output(devices: &Held<Devices>, name: Option<&[u16]>) -> Result<Held<Output>> {
    let mut made = null_mut();
    // SAFETY: a name that ends with a zero, and a place for it.
    let output = unsafe {
        let (table, this) = (devices.table(), devices.raw());
        let said = match name {
            Some(name) => (table.named)(this, name.as_ptr(), &mut made),
            None => (table.default)(this, OUT, ORDINARY, &mut made),
        };
        Held::<Output>::made(said, made)
    };
    output.map_err(doing("asking for the default device"))
}
fn client(output: &Held<Output>) -> Result<Held<Client>> {
    let mut made = null_mut();
    // SAFETY: the name of its kind, nothing to tell it, and a place for it.
    let client = unsafe {
        let said =
            (output.table().activate)(output.raw(), &Client::ID, ANYWHERE, null(), &mut made);
        Held::<Client>::made(said, made)
    };
    client.map_err(doing("asking the device for a stream"))
}
/// What the system mixes in for this device, and which channel goes where.
fn mix(client: &Held<Client>) -> Result<(Shape, u32)> {
    let mut format = null_mut();
    // SAFETY: a place for it.
    let said = unsafe { (client.table().mix)(client.raw(), &mut format) };
    check(said).map_err(doing("asking what the device plays"))?;
    if format.is_null() {
        return Err(failed("asking what the device plays", "nothing came"));
    }
    // SAFETY: it is there, and as long as it says; the rest is only read where it says that it is there. It is ours
    // to give back.
    unsafe {
        let shape = Shape {
            channels: (&raw const (*format).channels).read_unaligned(),
            rate: (&raw const (*format).rate).read_unaligned(),
        };
        let tag = (&raw const (*format).tag).read_unaligned();
        let more = (&raw const (*format).more).read_unaligned();
        let speakers = match tag == EXTENSIBLE && more >= 22 {
            true => (&raw const (*format).speakers).read_unaligned(),
            false => 0,
        };
        CoTaskMemFree(format.cast());
        Ok((shape, speakers))
    }
}

pub(super) struct Device {
    name: Vec<u16>,
    mix: Shape,
}
impl Device {
    pub fn now() -> Result<Self> {
        let _objects = Objects::begin();
        let output = output(&devices()?, None)?;
        let mut text = null_mut();
        // SAFETY: a place for it.
        let said = unsafe { (output.table().name)(output.raw(), &mut text) };
        check(said).map_err(doing("asking for the device's name"))?;
        let mut name = Vec::new();
        // SAFETY: a text that ends with a zero, or none; ours to give back.
        unsafe {
            while !text.is_null() && *text.add(name.len()) != 0 {
                name.push(*text.add(name.len()));
            }
            CoTaskMemFree(text.cast());
        }
        name.push(0);
        let (mix, _) = mix(&client(&output)?)?;
        Ok(Self { name, mix })
    }
    pub fn id(&self) -> Option<String> {
        Some(String::from_utf16_lossy(&self.name))
    }
    /// (Whatever a film has, the device plays what the system is set to.)
    pub fn shapes(&self, _: Shape) -> Vec<Shape> {
        vec![self.mix]
    }
    pub fn open(&self, shape: Shape, render: Render, tell: Tell) -> Result<Stream> {
        let state = Arc::new(State::new()?);
        let (ready, is_ready) = mpsc::channel();
        let run = {
            let (state, name) = (Arc::clone(&state), self.name.clone());
            move || {
                raise_this_thread();
                let _objects = Objects::begin();
                match Playing::open(&name, shape) {
                    Ok((devices, playing)) => {
                        let _ = ready.send(Ok(()));
                        let watch = Watch::begin(&devices, &tell);
                        if let Err(e) = &watch {
                            // (It is looked every now and then all the same.)
                            log::info!(
                                "audio output: nobody will say when sound goes elsewhere ({e})"
                            );
                        }
                        playing.go(render, &tell, &state);
                    }
                    Err(e) => {
                        let _ = ready.send(Err(e));
                    }
                }
            }
        };
        let thread = std::thread::Builder::new()
            .name("veylo-wasapi".into())
            .spawn(run)?;
        let stream = Stream {
            state,
            thread: Some(thread),
        };
        let said = is_ready.recv();
        said.map_err(|_| failed("opening the device", "its thread died"))??;
        Ok(stream)
    }
}

/// Lets the thread that answers the device go before whatever else keeps the
/// processor busy, by the service Windows has for that; it is taken back when
/// the thread ends.
fn raise_this_thread() {
    let task: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
    let mut index = 0;
    // SAFETY: a text that ends with a zero, and a place for a number; then the name this thread has for itself.
    unsafe {
        if AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut index).is_null() {
            log::info!("audio output: no multimedia class for the sound thread");
            SetThreadPriority(GetCurrentThread(), TIME_CRITICAL);
        }
    }
}

/// An event of the system: somebody waits until it is set.
struct Event(Handle);
// SAFETY: a number the system knows it by, good for every thread.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}
impl Event {
    fn new() -> Result<Self> {
        // SAFETY: one without a name, which goes back by itself once somebody has seen it.
        let event = unsafe { CreateEventW(null(), 0, 0, null()) };
        let why = std::io::Error::last_os_error;
        if event.is_null() {
            Err(failed("making an event", why()))
        } else {
            Ok(Self(event))
        }
    }
    fn set(&self) {
        // SAFETY: it is there as long as this is.
        unsafe { SetEvent(self.0) };
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: made by us, and nobody waits for it any more.
        unsafe { CloseHandle(self.0) };
    }
}
/// What the thread is to do, and what wakes it when that changes.
struct State {
    todo: AtomicU8,
    changed: Event,
}
const REST: u8 = 0;
const PLAY: u8 = 1;
const END: u8 = 2;
impl State {
    fn new() -> Result<Self> {
        Ok(Self {
            todo: AtomicU8::new(REST),
            changed: Event::new()?,
        })
    }
    fn set(&self, todo: u8) {
        self.todo.store(todo, Ordering::Release);
        self.changed.set();
    }
    fn get(&self) -> u8 {
        self.todo.load(Ordering::Acquire)
    }
    fn wait_for_the_end(&self) {
        while self.get() != END {
            // SAFETY: one event, which is there as long as this is.
            unsafe { WaitForMultipleObjects(1, &self.changed.0, 0, FOREVER) };
        }
    }
}
pub(super) struct Stream {
    state: Arc<State>,
    thread: Option<JoinHandle<()>>,
}
impl Stream {
    pub fn play(&self) -> Result<()> {
        self.state.set(PLAY);
        Ok(())
    }
    pub fn pause(&self) -> Result<()> {
        self.state.set(REST);
        Ok(())
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.state.set(END);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A stream of the system's, in the hands of its thread.
struct Playing {
    client: Held<Client>,
    buffer: Held<Buffer>,
    clock: Held<Clock>,
    /// The device wants more.
    wants: Event,
    shape: Shape,
    /// So many frames it holds.
    size: u32,
    /// Seconds for one step of its clock, and for one of the computer's.
    step: f64,
    tick: f64,
    /// Frames it was given.
    given: u64,
}
impl Playing {
    fn open(name: &[u16], shape: Shape) -> Result<(Held<Devices>, Self)> {
        let devices = devices()?;
        let output = output(&devices, Some(name))?;
        let mut client = self::client(&output)?;
        let (_, speakers) = mix(&client)?;
        let format = Format::of(shape, speakers);
        let ahead = AHEAD.as_micros() as i64 * 10;
        let begin = |client: &Held<Client>, how| {
            // SAFETY: a whole description, and no name for the session.
            let said = unsafe {
                let begin = client.table().begin;
                begin(client.raw(), SHARED, how, ahead, 0, &format, null())
            };
            check(said)
        };
        if let Err(e) = begin(&client, WAKE) {
            // (It may be set to something else since it was asked; and a stream that could not begin is of no use.)
            log::info!(
                "audio output: {shape} is not what the device mixes in ({e}); it is converted"
            );
            client = self::client(&output)?;
            begin(&client, WAKE | CONVERT).map_err(doing("opening the device"))?;
        }
        let wants = Event::new()?;
        let (mut size, mut per_second) = (0, 0);
        // SAFETY: an event that lives as long as the client, and a place for a number.
        unsafe {
            check((client.table().wake)(client.raw(), wants.0))
                .map_err(doing("waiting for the device"))?;
            check((client.table().size)(client.raw(), &mut size))
                .map_err(doing("asking for its room"))?;
        }
        let (buffer, clock) = (part::<Buffer>(&client)?, part::<Clock>(&client)?);
        // SAFETY: a place for a number.
        let said = unsafe { (clock.table().per_second)(clock.raw(), &mut per_second) };
        check(said).map_err(doing("asking for its clock"))?;
        let mut ticks = 0;
        // SAFETY: a place for a number.
        unsafe { QueryPerformanceFrequency(&mut ticks) };
        let playing = Self {
            client,
            buffer,
            clock,
            wants,
            shape,
            size,
            step: 1.0 / per_second.max(1) as f64,
            tick: 1.0 / ticks.max(1) as f64,
            given: 0,
        };
        Ok((devices, playing))
    }

    fn go(mut self, mut render: Render, tell: &Tell, state: &State) {
        let mut plays = false;
        loop {
            let done = match (state.get(), plays) {
                (END, _) => break,
                (REST, true) => {
                    plays = false;
                    // SAFETY: a client that has begun.
                    check(unsafe { (self.client.table().stop)(self.client.raw()) })
                }
                (PLAY, false) => {
                    plays = true;
                    // (It begins with something to play.)
                    self.fill(&mut render).and_then(|_| {
                        // SAFETY: as above.
                        check(unsafe { (self.client.table().start)(self.client.raw()) })
                    })
                }
                (PLAY, true) => self.fill(&mut render).map(|waiting| {
                    if waiting == 0 {
                        tell(News::Late);
                    }
                }),
                _ => Ok(()),
            };
            if let Err(e) = done {
                if GONE.contains(&e.0) {
                    log::info!("audio output: the device is not there any more ({e})");
                    tell(News::Gone);
                    state.wait_for_the_end();
                    break;
                }
                tell(News::Trouble(e.to_string()));
            }
            let events = [state.changed.0, self.wants.0];
            // (Where it is to rest, only what we say wakes it.)
            let many = if plays { 2 } else { 1 };
            // SAFETY: events that live longer than this.
            unsafe { WaitForMultipleObjects(many, events.as_ptr(), 0, FOREVER) };
        }
        if plays {
            // SAFETY: as above.
            unsafe { (self.client.table().stop)(self.client.raw()) };
        }
    }

    /// Fills what is free of its room, and says how many frames were still waiting there.
    fn fill(&mut self, render: &mut Render) -> std::result::Result<u32, Failed> {
        let (client, buffer) = (self.client.table(), self.buffer.table());
        let mut waiting = 0;
        // SAFETY: a place for a number.
        check(unsafe { (client.waiting)(self.client.raw(), &mut waiting) })?;
        let frames = self.size.saturating_sub(waiting);
        if frames == 0 {
            return Ok(waiting);
        }
        let behind = self.behind(waiting);
        let mut place = null_mut();
        // SAFETY: a place for where it is.
        check(unsafe { (buffer.take)(self.buffer.raw(), frames, &mut place) })?;
        let many = frames as usize * usize::from(self.shape.channels);
        if !place.is_null() {
            // SAFETY: as many floats as were asked for are there for us alone until they are given back; what is in
            // them is some number or other.
            let sound = unsafe { std::slice::from_raw_parts_mut(place.cast::<f32>(), many) };
            render(sound, behind);
        }
        self.given += u64::from(frames);
        // SAFETY: as many as were taken.
        check(unsafe { (buffer.give)(self.buffer.raw(), frames, 0) }).map(|()| waiting)
    }

    /// Seconds until what is written next is heard: what was given less what was heard of it, by the device's own
    /// clock, which knows of the way to a headset as well.
    fn behind(&self, waiting: u32) -> f64 {
        let rate = f64::from(self.shape.rate);
        let (mut place, mut at, mut now) = (0, 0, 0);
        // SAFETY: places for numbers.
        let said = unsafe {
            QueryPerformanceCounter(&mut now);
            (self.clock.table().place)(self.clock.raw(), &mut place, &mut at)
        };
        if said < 0 {
            let mut latency = 0;
            // SAFETY: a place for a number.
            unsafe { (self.client.table().latency)(self.client.raw(), &mut latency) };
            return f64::from(waiting) / rate + latency as f64 * 1e-7;
        }
        let mut heard = place as f64 * self.step;
        if place > 0 {
            // (Its place is from a little while ago, in tenths of a millionth of a second.)
            let since = now as f64 * self.tick - at as f64 * 1e-7;
            heard += since.clamp(0.0, 0.1);
        }
        (self.given as f64 / rate - heard).clamp(f64::from(waiting) / rate, 2.0)
    }
}
/// Another object that belongs to a client.
fn part<K: Kind>(client: &Held<Client>) -> Result<Held<K>> {
    let mut made = null_mut();
    // SAFETY: the name of its kind, and a place for it.
    let part = unsafe {
        let said = (client.table().part)(client.raw(), &K::ID, &mut made);
        Held::<K>::made(said, made)
    };
    part.map_err(doing("asking for a part of the stream"))
}

/// An object of ours (`IMMNotificationClient`), which the system tells when sound goes to another device.
#[repr(C)]
struct Listener {
    table: &'static ListenerTable,
    holders: AtomicU32,
    tell: Tell,
}
/// `PROPERTYKEY`.
#[repr(C)]
struct Property(Guid, u32);
#[repr(C)]
struct ListenerTable {
    base: Unknown,
    state: unsafe extern "system" fn(*mut c_void, *const u16, u32) -> i32,
    added: unsafe extern "system" fn(*mut c_void, *const u16) -> i32,
    removed: unsafe extern "system" fn(*mut c_void, *const u16) -> i32,
    default: unsafe extern "system" fn(*mut c_void, i32, i32, *const u16) -> i32,
    property: unsafe extern "system" fn(*mut c_void, *const u16, Property) -> i32,
}
const LISTENER: Guid = Guid::new(0x7991eec9_7e89_4d85_8390_6c703cec60c0);
const NO_SUCH_KIND: i32 = 0x8000_4002_u32 as i32;
static LISTENER_TABLE: ListenerTable = ListenerTable {
    base: Unknown {
        query,
        add,
        release,
    },
    state,
    added: named,
    removed: named,
    default: default_changed,
    property,
};
unsafe extern "system" fn query(
    this: *mut c_void,
    kind: *const Guid,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: the system hands over a name and a place, and `this` is one of ours.
    unsafe {
        let is_it = [UNKNOWN, LISTENER].contains(&*kind);
        *out = if is_it { this } else { null_mut() };
        if !is_it {
            return NO_SUCH_KIND;
        }
        add(this);
    }
    0
}
unsafe extern "system" fn add(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, which is there as long as somebody holds it.
    let holders = unsafe { &(*this.cast::<Listener>()).holders };
    holders.fetch_add(1, Ordering::Relaxed) + 1
}
unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    let this = this.cast::<Listener>();
    // SAFETY: as above; and with the last one it goes, as it was made.
    unsafe {
        let left = (*this).holders.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            drop(Box::from_raw(this));
        }
        left
    }
}
unsafe extern "system" fn state(_: *mut c_void, _: *const u16, _: u32) -> i32 {
    0
}
unsafe extern "system" fn named(_: *mut c_void, _: *const u16) -> i32 {
    0
}
unsafe extern "system" fn property(_: *mut c_void, _: *const u16, _: Property) -> i32 {
    0
}
unsafe extern "system" fn default_changed(
    this: *mut c_void,
    way: i32,
    use_: i32,
    _: *const u16,
) -> i32 {
    if (way, use_) == (OUT, ORDINARY) {
        // SAFETY: one of ours, which is there as long as it is told anything.
        unsafe { ((*this.cast::<Listener>()).tell)(News::Changed) };
    }
    0
}
/// As long as this is there, the listener is told.
struct Watch<'a> {
    devices: &'a Held<Devices>,
    listener: *mut c_void,
}
impl<'a> Watch<'a> {
    fn begin(devices: &'a Held<Devices>, tell: &Tell) -> std::result::Result<Self, Failed> {
        let listener = Box::new(Listener {
            table: &LISTENER_TABLE,
            holders: AtomicU32::new(1),
            tell: Arc::clone(tell),
        });
        let listener = Box::into_raw(listener).cast::<c_void>();
        // SAFETY: an object as the system wants it; where it is not taken it goes at once.
        unsafe {
            let said = check((devices.table().tell)(devices.raw(), listener));
            if said.is_err() {
                release(listener);
            }
            said.map(|()| Self { devices, listener })
        }
    }
}
impl Drop for Watch<'_> {
    fn drop(&mut self) {
        // SAFETY: the one that was given; after that it is told nothing any more, and we let go of it.
        unsafe {
            (self.devices.table().tell_no_more)(self.devices.raw(), self.listener);
            release(self.listener);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32 as Count;

    #[test]
    fn a_format_is_laid_out_as_the_system_reads_it() {
        assert_eq!(size_of::<Format>(), 40);
        let format = Format::of(
            Shape {
                channels: 6,
                rate: 48_000,
            },
            0x3f,
        );
        let (frame, second) = (format.bytes_a_frame, format.bytes_a_second);
        assert_eq!((frame, second), (24, 1_152_000));
    }

    /// The system holds it as long as it likes, and tells it of other things as well.
    #[test]
    fn only_another_default_device_is_news() {
        let told = Arc::new(Count::new(0));
        let tell: Tell = {
            let told = Arc::clone(&told);
            Arc::new(move |news| {
                assert!(matches!(news, News::Changed));
                told.fetch_add(1, Ordering::Relaxed);
            })
        };
        let listener = Box::new(Listener {
            table: &LISTENER_TABLE,
            holders: AtomicU32::new(1),
            tell,
        });
        let this = Box::into_raw(listener).cast::<c_void>();
        // SAFETY: called as the system does, and let go of once for each time it was held.
        unsafe {
            let (mut same, mut none) = (null_mut(), this);
            assert_eq!(query(this, &LISTENER, &mut same), 0);
            assert_eq!(query(this, &Client::ID, &mut none), NO_SUCH_KIND);
            assert!(same == this && none.is_null());
            for (way, use_) in [(OUT, ORDINARY), (1, ORDINARY), (OUT, 1)] {
                default_changed(this, way, use_, null());
            }
            named(this, null());
            state(this, null(), 4);
            property(this, null(), Property(UNKNOWN, 2));
            assert_eq!((release(this), told.load(Ordering::Relaxed)), (1, 1));
            assert_eq!((Arc::strong_count(&told), release(this)), (2, 0));
        }
        assert_eq!(Arc::strong_count(&told), 1);
    }
}
