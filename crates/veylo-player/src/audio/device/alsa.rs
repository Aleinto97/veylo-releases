//! ALSA (`libasound.so.2`, opened at run time): for a Linux where neither PipeWire nor PulseAudio answers.
//!
//! A thread makes sound a period at a time, and waits until the device has room for the next one.

use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CStr};
use std::ptr::NonNull;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use veylo_base::library::Library;

use super::{failed, News, Render, Shape, Tell, AHEAD};
use crate::Result;

type Pcm = *mut c_void;
/// The functions of `<alsa/pcm.h>` that are used here.
struct Api {
    open: unsafe extern "C" fn(*mut Pcm, *const c_char, c_int, c_int) -> c_int,
    set: unsafe extern "C" fn(Pcm, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int,
    get: unsafe extern "C" fn(Pcm, *mut c_ulong, *mut c_ulong) -> c_int,
    wait: unsafe extern "C" fn(Pcm, c_int) -> c_int,
    write: unsafe extern "C" fn(Pcm, *const c_void, c_ulong) -> c_long,
    delay: unsafe extern "C" fn(Pcm, *mut c_long) -> c_int,
    recover: unsafe extern "C" fn(Pcm, c_int, c_int) -> c_int,
    drop: unsafe extern "C" fn(Pcm) -> c_int,
    prepare: unsafe extern "C" fn(Pcm) -> c_int,
    close: unsafe extern "C" fn(Pcm) -> c_int,
    say: unsafe extern "C" fn(c_int) -> *const c_char,
}
const PLAYBACK: c_int = 0;
const INTERLEAVED: c_int = 3;
/// `SND_PCM_FORMAT_*`, for numbers as this processor has them.
const FLOAT: c_int = if cfg!(target_endian = "little") {
    14
} else {
    15
};
const S32: c_int = if cfg!(target_endian = "little") {
    10
} else {
    11
};
const S16: c_int = if cfg!(target_endian = "little") { 2 } else { 3 };
/// The device was late (`EPIPE`): it had played all it was given.
const LATE: c_int = -32;

impl Api {
    fn get() -> Result<&'static Self> {
        static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
        let api = API.get_or_init(Self::load);
        api.as_ref().map_err(|e| failed("opening ALSA", e))
    }
    fn load() -> std::result::Result<Self, String> {
        // SAFETY: a library of the system, which does nothing when it is opened; each function is taken for what
        // `<alsa/pcm.h>` says it is.
        unsafe {
            let library = Library::open("libasound.so.2")?;
            Ok(Self {
                open: library.get("snd_pcm_open")?,
                set: library.get("snd_pcm_set_params")?,
                get: library.get("snd_pcm_get_params")?,
                wait: library.get("snd_pcm_wait")?,
                write: library.get("snd_pcm_writei")?,
                delay: library.get("snd_pcm_delay")?,
                recover: library.get("snd_pcm_recover")?,
                drop: library.get("snd_pcm_drop")?,
                prepare: library.get("snd_pcm_prepare")?,
                close: library.get("snd_pcm_close")?,
                say: library.get("snd_strerror")?,
            })
        }
    }
    fn why(&self, code: c_int) -> String {
        // SAFETY: it says something about every number there is, in a text that stays.
        unsafe { CStr::from_ptr((self.say)(code)) }
            .to_string_lossy()
            .into_owned()
    }
    /// What a call says, if that is an error.
    fn check(&self, doing: &str, code: c_int) -> Result<()> {
        if code < 0 {
            Err(failed(doing, self.why(code)))
        } else {
            Ok(())
        }
    }
}

/// The device the system calls "default", whatever that is.
pub(super) struct Device(&'static Api);
impl Device {
    pub fn now() -> Result<Self> {
        Api::get().map(Self)
    }
    /// (Another one never takes its place without a word: the name stays.)
    pub fn id(&self) -> Option<String> {
        None
    }
    /// (It takes about anything, and makes it what the hardware needs.)
    pub fn shapes(&self, wanted: Shape) -> Vec<Shape> {
        let rate = wanted.rate.clamp(8_000, 192_000);
        let counts = [wanted.channels, 2];
        let counts = &counts[usize::from(wanted.channels == 2)..];
        counts
            .iter()
            .map(|&channels| Shape { channels, rate })
            .collect()
    }
    pub fn open(&self, shape: Shape, render: Render, tell: Tell) -> Result<Stream> {
        let line = Line::open(self.0, shape)?;
        let state = Arc::new(State::default());
        let run = {
            let state = Arc::clone(&state);
            move || line.play(shape, render, &tell, &state)
        };
        let thread = std::thread::Builder::new()
            .name("veylo-alsa".into())
            .spawn(run)?;
        Ok(Stream {
            state,
            thread: Some(thread),
        })
    }
}

/// What the thread is to do.
#[derive(Clone, Copy, Default, PartialEq)]
enum Todo {
    #[default]
    Rest,
    Play,
    End,
}
#[derive(Default)]
struct State {
    todo: Mutex<Todo>,
    changed: Condvar,
}
impl State {
    fn lock(&self) -> MutexGuard<'_, Todo> {
        self.todo.lock().unwrap_or_else(|p| p.into_inner())
    }
    fn set(&self, todo: Todo) {
        *self.lock() = todo;
        self.changed.notify_all();
    }
    /// Waits as long as it is to do this.
    fn wait_while(&self, is: impl Fn(Todo) -> bool) -> Todo {
        let waited = self.changed.wait_while(self.lock(), |todo| is(*todo));
        *waited.unwrap_or_else(|p| p.into_inner())
    }
}
pub(super) struct Stream {
    state: Arc<State>,
    thread: Option<JoinHandle<()>>,
}
impl Stream {
    pub fn play(&self) -> Result<()> {
        self.state.set(Todo::Play);
        Ok(())
    }
    pub fn pause(&self) -> Result<()> {
        self.state.set(Todo::Rest);
        Ok(())
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.state.set(Todo::End);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// An open device, and which numbers it takes.
struct Line {
    api: &'static Api,
    pcm: NonNull<c_void>,
    format: c_int,
    /// So many frames are made at once.
    period: usize,
}
// SAFETY: it may be used by any one thread at a time.
unsafe impl Send for Line {}
impl Line {
    fn open(api: &'static Api, shape: Shape) -> Result<Self> {
        let mut pcm = std::ptr::null_mut();
        // SAFETY: a place for the answer, and a name that ends as it should.
        let said = unsafe { (api.open)(&mut pcm, c"default".as_ptr(), PLAYBACK, 0) };
        api.check("opening the device", said)?;
        let pcm = NonNull::new(pcm).ok_or_else(|| failed("opening the device", "nothing came"))?;
        let mut line = Self {
            api,
            pcm,
            format: FLOAT,
            period: 0,
        };
        let ahead = AHEAD.as_micros() as c_uint;
        let mut set = |format| {
            line.format = format;
            let (channels, rate) = (c_uint::from(shape.channels), shape.rate);
            // SAFETY: an open device, and numbers.
            unsafe { (api.set)(pcm.as_ptr(), format, INTERLEAVED, channels, rate, 1, ahead) }
        };
        let mut said = set(FLOAT);
        for format in [S32, S16] {
            if said < 0 {
                said = set(format);
            }
        }
        api.check(&format!("setting it to {shape}"), said)?;
        let (mut all, mut period) = (0, 0);
        // SAFETY: an open device, and places for two numbers.
        let said = unsafe { (api.get)(pcm.as_ptr(), &mut all, &mut period) };
        api.check("asking for its period", said)?;
        line.period = (period as usize).clamp(64, 16_384);
        Ok(line)
    }

    fn play(self, shape: Shape, mut render: Render, tell: &Tell, state: &State) {
        let mut sound = vec![0.0; self.period * usize::from(shape.channels)];
        let mut rests = false;
        loop {
            match *state.lock() {
                Todo::End => return,
                Todo::Rest => rests = true,
                Todo::Play => {}
            }
            if std::mem::take(&mut rests) {
                // What it still had to play is not worth waiting for: that is silence by now.
                self.call(self.api.drop);
                if state.wait_while(|todo| todo == Todo::Rest) == Todo::End {
                    return;
                }
                self.call(self.api.prepare);
            }
            if let Err(e) = self.make_room(tell) {
                tell(News::Trouble(e.to_string()));
                tell(News::Gone);
                state.wait_while(|todo| todo != Todo::End);
                return;
            }
            render(&mut sound, self.behind(shape));
            if let Err(e) = self.write(&sound, shape, tell) {
                tell(News::Trouble(e.to_string()));
                tell(News::Gone);
                state.wait_while(|todo| todo != Todo::End);
                return;
            }
        }
    }
    fn call(&self, what: unsafe extern "C" fn(Pcm) -> c_int) -> c_int {
        // SAFETY: an open device.
        unsafe { what(self.pcm.as_ptr()) }
    }
    /// Seconds until what is written next is heard.
    fn behind(&self, shape: Shape) -> f64 {
        let mut frames = 0;
        // SAFETY: an open device, and a place for a number.
        let said = unsafe { (self.api.delay)(self.pcm.as_ptr(), &mut frames) };
        // (A device that has not begun, or was late, has none.)
        let frames = if said < 0 { 0 } else { frames.max(0) };
        (frames as f64 / f64::from(shape.rate)).min(2.0)
    }
    /// Waits until there is room for a period.
    fn make_room(&self, tell: &Tell) -> Result<()> {
        // SAFETY: an open device.
        let said = unsafe { (self.api.wait)(self.pcm.as_ptr(), 1000) };
        match said {
            0 => Err(failed(
                "waiting for the device",
                "it plays nothing any more",
            )),
            1.. => Ok(()),
            _ => self.recover(said, tell),
        }
    }
    /// Goes on after something that may pass: it was late, or the computer slept.
    fn recover(&self, code: c_int, tell: &Tell) -> Result<()> {
        if code == LATE {
            tell(News::Late);
        }
        // SAFETY: an open device.
        let said = unsafe { (self.api.recover)(self.pcm.as_ptr(), code, 1) };
        self.api.check("playing", said)
    }
    fn write(&self, sound: &[f32], shape: Shape, tell: &Tell) -> Result<()> {
        match self.format {
            FLOAT => self.write_all(sound, shape, tell),
            S32 => {
                let sound: Vec<i32> = sound
                    .iter()
                    .map(|v| (f64::from(*v) * 2_147_483_647.0) as i32)
                    .collect();
                self.write_all(&sound, shape, tell)
            }
            _ => {
                let sound: Vec<i16> = sound
                    .iter()
                    .map(|v| (*v * 32_767.0).round() as i16)
                    .collect();
                self.write_all(&sound, shape, tell)
            }
        }
    }
    /// (`T` is the kind of number that the device was set to.)
    fn write_all<T: Copy>(&self, mut sound: &[T], shape: Shape, tell: &Tell) -> Result<()> {
        let channels = usize::from(shape.channels);
        while sound.len() >= channels {
            let frames = sound.len() / channels;
            // SAFETY: an open device, and as many whole frames of the kind it was set to as it is told.
            let said = unsafe {
                (self.api.write)(self.pcm.as_ptr(), sound.as_ptr().cast(), frames as c_ulong)
            };
            match usize::try_from(said) {
                Ok(written) => sound = &sound[(written * channels).min(sound.len())..],
                Err(_) => self.recover(said as c_int, tell)?,
            }
        }
        Ok(())
    }
}
impl Drop for Line {
    fn drop(&mut self) {
        self.call(self.api.close);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_asked_for_what_the_film_has_and_for_stereo_after_that() {
        // (Where there is no ALSA there is no device either.)
        let Ok(device) = Device::now() else { return };
        let shapes = |channels, rate| {
            let shapes = device.shapes(Shape { channels, rate });
            shapes
                .iter()
                .map(|shape| (shape.channels, shape.rate))
                .collect::<Vec<_>>()
        };
        assert_eq!(shapes(2, 44_100), [(2, 44_100)]);
        assert_eq!(shapes(6, 48_000), [(6, 48_000), (2, 48_000)]);
        assert_eq!(shapes(8, 768_000), [(8, 192_000), (2, 192_000)]);
    }
}
