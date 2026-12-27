//! LG's pipeline for the tests: it does what the television's was measured to
//! do (OLED CX, webOS 5.6) and nothing else is known about it here.
//!
//! * It comes up once it has a few pictures and sound where they begin.
//! * It runs by its sound and stands where that ends.
//! * Five times a second it tells the time of the picture shown last.
//! * It takes 15 MB of pictures and about a second of sound.
//!
//! [`Plan`] says what goes wrong; [`Report`] what was seen on the screen.

use std::collections::BTreeMap;
use std::ffi::{c_void, CString};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::api::{Callback, Fed};

/// How the picture stops.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stops {
    /// The time of the last one is told again and again.
    Repeated,
    /// Nothing is told any more.
    Quiet,
    /// The time goes on as if pictures did.
    Unnoticed,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Plan {
    /// So long after playback began, in the first so many pipelines.
    pub stops: Option<(f64, Stops, usize)>,
    /// Only where Dolby Vision is on (that never comes up without `stops`).
    pub dolby_only: bool,
    pub max_bytes: Option<usize>,
    /// An error is reported so long after playback began, in the first so
    /// many pipelines.
    pub breaks: Option<(f64, usize)>,
    /// `Load` says no.
    pub refuses: bool,
}

/// A picture on the screen: its own time, and how late it was.
#[derive(Debug, Clone, Copy)]
pub struct Shown {
    pub time: f64,
    pub late: f64,
    pub load: usize,
}

#[derive(Debug, Default)]
pub struct Report {
    pub loads: Vec<String>,
    pub shown: Vec<Shown>,
    /// The pictures still to be shown at each pause.
    pub pauses: Vec<usize>,
    pub full: usize,
    /// Access units as they were handed over (the first few).
    pub units: Vec<Vec<u8>>,
    /// Holes in the sound.
    pub holes: usize,
    /// Seconds a busy computer kept the television from running: its clock
    /// stood, the player's did not.
    pub stood: f64,
}

static PLAN: Mutex<Plan> = Mutex::new(Plan {
    stops: None,
    dolby_only: false,
    max_bytes: None,
    breaks: None,
    refuses: false,
});
static REPORT: Mutex<Option<Report>> = Mutex::new(None);
/// There is one television.
static ALONE: Mutex<()> = Mutex::new(());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The television for one test, with `plan`.
pub fn television(plan: Plan) -> MutexGuard<'static, ()> {
    let alone = lock(&ALONE);
    *lock(&PLAN) = plan;
    *lock(&REPORT) = Some(Report::default());
    super::set_host(super::Host {
        app_id: "test".into(),
        window_id: "window".into(),
    });
    alone
}

pub fn report<T>(read: impl FnOnce(&Report) -> T) -> T {
    read(lock(&REPORT).get_or_insert_default())
}

fn note(write: impl FnOnce(&mut Report)) {
    write(lock(&REPORT).get_or_insert_default());
}

struct State {
    stop: bool,
    up: bool,
    playing: bool,
    began: Option<Instant>,
    loaded_at: Instant,
    /// The pictures waiting: time in ns, bytes.
    pictures: BTreeMap<i64, usize>,
    bytes: usize,
    sound_end: Option<f64>,
    clock: f64,
}

struct Pipe {
    state: Mutex<State>,
    changed: Condvar,
    start: f64,
    sound: bool,
    dolby: bool,
    load: usize,
    plan: Plan,
}

#[derive(Default)]
pub struct Player {
    pipe: Option<Arc<Pipe>>,
    thread: Option<JoinHandle<()>>,
}

fn number(message: &str, key: &str) -> f64 {
    let at = message.find(&format!("\"{key}\":")).expect(key) + key.len() + 3;
    let rest = &message[at..];
    let end = rest.find([',', '}']).unwrap_or(rest.len());
    rest[..end].parse().expect(key)
}

struct User(*mut c_void);
// SAFETY: the events it points at outlive the thread, which `unload` joins.
unsafe impl Send for User {}

impl Player {
    pub fn new() -> Result<Self, String> {
        Ok(Self::default())
    }

    pub fn load(&mut self, message: &str, callback: Callback, user: *mut c_void) -> bool {
        let load = {
            let mut report = lock(&REPORT);
            let report = report.get_or_insert_default();
            report.loads.push(message.to_owned());
            report.loads.len()
        };
        if lock(&PLAN).refuses {
            return false;
        }
        let pipe = Arc::new(Pipe {
            state: Mutex::new(State {
                stop: false,
                up: false,
                playing: false,
                began: None,
                loaded_at: Instant::now(),
                pictures: BTreeMap::new(),
                bytes: 0,
                sound_end: None,
                clock: 0.0,
            }),
            changed: Condvar::new(),
            start: number(message, "ptsToDecode") / 1e9,
            sound: message.contains("\"needAudio\":true"),
            dolby: message.contains("DolbyHdrInfo"),
            load,
            plan: *lock(&PLAN),
        });
        self.pipe = Some(Arc::clone(&pipe));
        let user = User(user);
        self.thread = Some(std::thread::spawn(move || {
            let user = user;
            run(&pipe, callback, user.0);
        }));
        true
    }

    fn state(&self) -> Option<MutexGuard<'_, State>> {
        self.pipe.as_ref().map(|p| lock(&p.state))
    }

    pub fn load_completed(&self) -> bool {
        self.state().is_some_and(|s| s.up)
    }

    pub fn play(&mut self) -> bool {
        if let Some(mut s) = self.state() {
            s.playing = true;
            s.began.get_or_insert_with(Instant::now);
        }
        true
    }

    pub fn pause(&mut self) -> bool {
        let left = self.state().map(|mut s| {
            assert!(s.playing || s.began.is_none(), "a second pause breaks it");
            s.playing = false;
            s.pictures.len()
        });
        note(|r| r.pauses.extend(left));
        true
    }

    pub fn set_hdr_info(&mut self, _: &str) -> bool {
        true
    }

    pub fn feed(&mut self, message: &str) -> Fed {
        let Some(pipe) = self.pipe.as_ref() else {
            return Fed::Refused;
        };
        let (bytes, time) = (
            number(message, "bufferSize") as usize,
            number(message, "pts"),
        );
        let mut s = lock(&pipe.state);
        if number(message, "esData") > 1.5 {
            // Dolby Digital in frames of 32 ms, or 16-bit stereo.
            let secs = if lock(&REPORT).as_ref().unwrap().loads[pipe.load - 1].contains("PCM") {
                bytes as f64 / 192_000.0
            } else {
                super::payload::SILENCE_SECS
            };
            let time = time / 1e9;
            if s.sound_end.is_some_and(|end| end - s.clock > 1.1) {
                return Fed::Later;
            }
            if s.sound_end.is_some_and(|end| time > end + 0.005) {
                note(|r| r.holes += 1);
            }
            s.sound_end = Some(s.sound_end.unwrap_or(time).max(time + secs));
            return Fed::Taken;
        }
        if s.bytes > 0 && s.bytes + bytes > pipe.plan.max_bytes.unwrap_or(15 << 20) {
            note(|r| r.full += 1);
            return Fed::Later;
        }
        note(|r| {
            if r.units.len() < 64 {
                let at = message.find("0x").unwrap() + 2;
                let hex: String = message[at..].chars().take_while(|c| *c != '"').collect();
                let from = usize::from_str_radix(&hex, 16).unwrap() as *const u8;
                // SAFETY: the bytes the message points at, as the library reads them.
                let unit = unsafe { std::slice::from_raw_parts(from, bytes) };
                r.units.push(unit.to_vec());
            }
        });
        s.pictures.insert(time as i64, bytes);
        s.bytes += bytes;
        Fed::Taken
    }

    fn unload(&mut self) {
        if let Some(pipe) = self.pipe.take() {
            lock(&pipe.state).stop = true;
            pipe.changed.notify_all();
        }
        if let Some(thread) = self.thread.take() {
            thread.join().expect("the pipeline's thread");
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.unload();
    }
}

fn run(pipe: &Pipe, callback: Callback, user: *mut c_void) {
    let tell = |kind, value, text: &str| {
        let text = CString::new(text).unwrap();
        // SAFETY: as the library calls it, from its own thread, until unloaded.
        unsafe { callback(kind, value, text.as_ptr(), user) };
    };
    let ours = !pipe.plan.dolby_only || pipe.dolby;
    let stops = pipe.plan.stops.filter(|s| ours && pipe.load <= s.2);
    let never = pipe.plan.dolby_only && pipe.plan.stops.is_none() && pipe.dolby;
    let mut breaks = pipe.plan.breaks.filter(|b| pipe.load <= b.1);
    let mut broken = false;
    let (mut then, mut told, mut shown_at) = (Instant::now(), Instant::now(), None::<Instant>);
    let mut last = None::<i64>;
    let mut s = lock(&pipe.state);
    s.clock = pipe.start;
    while !s.stop {
        let waited = pipe.changed.wait_timeout(s, Duration::from_millis(2));
        s = waited.unwrap_or_else(|e| e.into_inner()).0;
        let now = Instant::now();
        // (A busy machine makes nothing late: only the player can.)
        let real = now.duration_since(then).as_secs_f64();
        let took = real.min(0.01);
        if real > took {
            note(|r| r.stood += real - took);
        }
        then = now;
        if !s.up {
            let sound = !pipe.sound || s.sound_end.is_some_and(|end| end > pipe.start);
            let waited = s.loaded_at.elapsed() > Duration::from_millis(100);
            if !never && sound && waited && s.pictures.len() >= 4 {
                s.up = true;
                drop(s);
                tell(22, 0, "true");
                s = lock(&pipe.state);
            }
            continue;
        }
        let ran = s.began.map_or(0.0, |t| t.elapsed().as_secs_f64());
        if breaks.take_if(|b| ran > b.0).is_some() {
            broken = true;
            drop(s);
            tell(9, 0, "{\"errorCode\":100}");
            s = lock(&pipe.state);
        }
        let stopped = stops.filter(|p| ran > p.0).map(|p| p.1);
        if s.playing && !broken {
            let to = s.clock + took;
            s.clock = match s.sound_end.filter(|_| pipe.sound) {
                Some(end) => to.min(end.max(s.clock)),
                None => to,
            };
            // One at a time, as often as the panel can.
            let free = shown_at.is_none_or(|t: Instant| t.elapsed().as_secs_f64() > 1.0 / 121.0);
            let due = s.pictures.first_key_value().map(|(t, n)| (*t, *n));
            let due = due.filter(|p| p.0 as f64 / 1e9 <= s.clock && free && stopped.is_none());
            if let Some((time, bytes)) = due {
                s.pictures.remove(&time);
                s.bytes -= bytes;
                // Those from before the start only prepare the first one shown.
                if time as f64 / 1e9 >= pipe.start - 0.001 {
                    last = Some(time);
                    shown_at = Some(now);
                    note(|r| {
                        r.shown.push(Shown {
                            time: time as f64 / 1e9,
                            late: s.clock - time as f64 / 1e9,
                            load: pipe.load,
                        })
                    });
                }
            }
        }
        if told.elapsed() >= Duration::from_millis(200) {
            told = now;
            let time = match stopped {
                Some(Stops::Quiet) => None,
                Some(Stops::Unnoticed) => Some((s.clock * 1e9) as i64),
                _ => last,
            };
            if let Some(time) = time.filter(|_| s.playing) {
                drop(s);
                tell(super::EVENT_TIME, time, "");
                s = lock(&pipe.state);
            }
        }
    }
}
