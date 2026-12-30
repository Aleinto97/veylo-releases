//! Straight to the sound device of the system: ALSA on Linux, where no sound server answers, WASAPI on Windows,
//! CoreAudio on the Mac. Each has a door of its own here, and all doors are alike: `Device::now` finds the device
//! that sound goes to, `Device::open` makes a [`Stream`] on it, and [`News`] tell what becomes of that.
//!
//! A stream lives on a thread of its own ([`Owner`]), which has it rest while the film stands still, and makes a new
//! one when its device goes, or when sound goes somewhere else.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Duration;
use veylo_base::log;

use super::mix::Remixer;
use super::{now_ms, Ask, Inner, FAST_REOPEN_ATTEMPTS, NEVER, REOPEN_INTERVAL_MS, REST_AFTER_MS};
use crate::sync::MasterClock;
use crate::{PlayerError, Result};

#[cfg(target_os = "linux")]
mod alsa;
#[cfg(target_os = "macos")]
mod coreaudio;
#[cfg(windows)]
mod wasapi;
#[cfg(target_os = "linux")]
use alsa::{Device, Stream};
#[cfg(target_os = "macos")]
use coreaudio::{Device, Stream};
#[cfg(windows)]
use wasapi::{Device, Stream};

/// What this system's door is called in the log.
pub(super) const NAME: &str = match () {
    _ if cfg!(windows) => "wasapi",
    _ if cfg!(target_os = "macos") => "coreaudio",
    _ => "alsa",
};
/// How much sound a device is given ahead: with less, whatever keeps the processor busy is heard. (The Mac has its own
/// way.)
#[cfg(not(target_os = "macos"))]
const AHEAD: Duration = Duration::from_millis(60);

/// What a stream is made of, in 32-bit floats one channel after the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shape {
    channels: u16,
    rate: u32,
}
impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} Hz {} ch", self.rate, self.channels)
    }
}
/// Makes the next sound, which will be heard in so many seconds.
type Render = Box<dyn FnMut(&mut [f32], f64) + Send>;
/// Is told what becomes of a stream, by whichever thread knows.
type Tell = Arc<dyn Fn(News) + Send + Sync>;
#[derive(Debug)]
enum News {
    /// Its device is gone, or does not want it any more.
    Gone,
    /// Sound goes to another device now, or this one plays in another way.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    Changed,
    /// The device ran out of sound.
    Late,
    /// Something did not work that may work the next time.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Trouble(String),
}

fn failed(doing: &str, why: impl fmt::Display) -> PlayerError {
    PlayerError::Audio(format!("{doing}: {why}"))
}

/// Plays a queue laid out for one channel count on a device with another
/// (a reopen onto a different device). Built off the real-time thread; its
/// scratch only grows if a callback is larger than any seen before.
struct OutputRemix {
    remixer: Remixer,
    scratch: Vec<f32>,
}
impl OutputRemix {
    /// `None` when the layouts match.
    fn new(queue_ch: usize, device_ch: usize) -> Option<Self> {
        (queue_ch != device_ch).then(|| Self {
            remixer: Remixer::new(queue_ch, device_ch),
            scratch: vec![0.0; CALLBACK_SCRATCH_FRAMES * queue_ch],
        })
    }
}
/// Frames the scratch buffers of a stream are sized for up front.
const CALLBACK_SCRATCH_FRAMES: usize = 16_384;

/// Render one device buffer of `data` (device layout), remixing from the
/// queue layout when they differ.
fn render_device(inner: &Inner, remix: &mut Option<OutputRemix>, data: &mut [f32], latency: f64) {
    let Some(m) = remix else {
        inner.render(data, latency);
        return;
    };
    let out_ch = m.remixer.out_channels();
    let frames = data.len() / out_ch;
    let need = frames * m.remixer.in_channels();
    if m.scratch.len() < need {
        m.scratch.resize(need, 0.0);
    }
    let buf = &mut m.scratch[..need];
    inner.render(buf, latency);
    m.remixer
        .process_to_slice(buf, &mut data[..frames * out_ch]);
    data[frames * out_ch..].fill(0.0);
}

/// Has the stream made anew when its device went, or when it is another one now: that gets its own channels and rate.
/// What else goes wrong is noted.
fn listen(inner: &Arc<Inner>) -> Tell {
    let inner = Arc::clone(inner);
    let (late, trouble) = (AtomicU64::new(0), AtomicU64::new(0));
    // (Whatever happens again and again is noted less and less.)
    let is_news = |count: &AtomicU64| {
        let count = count.fetch_add(1, Ordering::Relaxed) + 1;
        (count <= 4 || count.is_power_of_two()).then_some(count)
    };
    Arc::new(move |news| match news {
        News::Gone | News::Changed => {
            if !inner.reopen.needs_reopen() {
                let what = match news {
                    News::Gone => "the device went away",
                    _ => "the device sound goes to changed",
                };
                log::info!("audio output: {what}; opening the stream anew");
            }
            inner.reopen.signal();
        }
        News::Late => {
            if let Some(count) = is_news(&late) {
                log::warn!("audio output: the device ran out of sound #{count}");
            }
        }
        News::Trouble(why) => {
            if let Some(count) = is_news(&trouble) {
                log::warn!("audio output: trouble #{count}: {why}");
            }
        }
    })
}

/// A stream that plays, and which device that is on.
type Playing = (Stream, Option<String>);

/// Plays what `inner` has on a device in this shape.
fn start(device: &Device, shape: Shape, inner: &Arc<Inner>) -> Result<Playing> {
    let mut remix = OutputRemix::new(inner.device_channels, usize::from(shape.channels));
    let source = Arc::clone(inner);
    let render = move |data: &mut [f32], latency: f64| {
        render_device(&source, &mut remix, data, latency);
    };
    let stream = device.open(shape, Box::new(render), listen(inner))?;
    stream.play()?;
    Ok((stream, device.id()))
}
/// Opens the device sound goes to for a film of that rate, with so many channels where it has them.
fn open(rate: u32, clock: &Arc<MasterClock>, channels: u16) -> Result<(Playing, Arc<Inner>)> {
    let device = Device::now()?;
    let mut why = None;
    for shape in device.shapes(Shape { channels, rate }) {
        let channels = usize::from(shape.channels);
        let inner = Arc::new(Inner::new(rate, shape.rate, channels, Arc::clone(clock)));
        match start(&device, shape, &inner) {
            Ok(playing) => {
                log::info!("audio output: {NAME} {shape} (stream {rate} Hz)");
                return Ok((playing, inner));
            }
            Err(e) => {
                log::info!("audio output: {NAME} {shape} refused ({e})");
                why = Some(e);
            }
        }
    }
    Err(why.unwrap_or_else(|| failed("opening the device", "it offers nothing")))
}
/// Opens it anew for what is there already (after an error, or when it is another one now). What waits to be played
/// stays as it is, and the stream follows the device: at another rate (a 44.1 kHz Bluetooth headset in the place of
/// a 48 kHz output) the callback resamples to it ([`Inner::set_device_rate`]); with other channels (5.1 over HDMI
/// unplugged, stereo speakers left) it remixes to them ([`OutputRemix`]).
fn open_again(inner: &Arc<Inner>) -> Result<Playing> {
    let device = Device::now()?;
    let had = Shape {
        channels: inner.device_channels as u16,
        rate: inner.device_rate(),
    };
    let mut why = None;
    for shape in device.shapes(had) {
        // Before the new stream asks for the first time: it plays at that rate.
        inner.set_device_rate(shape.rate);
        match start(&device, shape, inner) {
            Ok(playing) => {
                if shape != had {
                    log::info!("audio output: the device plays {shape} now, instead of {had}");
                }
                let channels = u32::from(shape.channels);
                inner.out_channels.store(channels, Ordering::Release);
                return Ok(playing);
            }
            Err(e) => why = Some(e),
        }
    }
    Err(why.unwrap_or_else(|| failed("opening the device", "it offers nothing")))
}

/// The thread that owns a stream, for as long as this lives.
#[derive(Default)]
pub(super) struct Owner {
    ask: Option<mpsc::Sender<Ask>>,
    thread: Option<JoinHandle<()>>,
}
impl Owner {
    pub fn open(rate: u32, clock: Arc<MasterClock>, channels: u16) -> Result<(Self, Arc<Inner>)> {
        let (ready, is_ready) = mpsc::channel();
        let (ask, asked) = mpsc::channel();
        let reopen = ask.clone();
        let run = move || match open(rate, &clock, channels) {
            Ok((playing, inner)) => {
                let tell = || inner.reopen_tx.lock().unwrap_or_else(|p| p.into_inner());
                *tell() = Some(reopen);
                let _ = ready.send(Ok(Arc::clone(&inner)));
                keep(playing, &inner, &asked);
                // (Nobody hears it any more.)
                tell().take();
            }
            Err(e) => {
                let _ = ready.send(Err(e));
            }
        };
        let name = "veylo-audio-out".to_owned();
        let thread = std::thread::Builder::new().name(name).spawn(run)?;
        let owner = Self {
            ask: Some(ask),
            thread: Some(thread),
        };
        let said = is_ready.recv();
        let inner = said.map_err(|_| failed("opening the device", "its thread died"))??;
        Ok((owner, inner))
    }
    pub fn wake(&self) {
        if let Some(ask) = &self.ask {
            let _ = ask.send(Ask::Wake);
        }
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        // (`Inner` can ask as well: that nobody does any more is not enough.)
        if let Some(ask) = self.ask.take() {
            let _ = ask.send(Ask::Stop);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A stream that asked for nothing for this long is made anew: its device may have gone without a word.
const STALLED_STREAM_MS: u64 = 1_500;
/// How often it is looked which device sound goes to, in case nobody says so.
const DEFAULT_DEVICE_POLL_MS: u64 = 2_000;

/// Keeps a stream alive: makes it anew after its device went away, when it asks for nothing any more, or when sound
/// goes to another device; until [`Ask::Stop`], or until nobody can ask any more.
fn keep((stream, mut on): Playing, inner: &Arc<Inner>, asked: &mpsc::Receiver<Ask>) {
    let mut stream = Some(stream);
    let mut next_look = now_ms() + DEFAULT_DEVICE_POLL_MS;
    // Paused for a while the device rests: it would ask for silence a hundred times a second, and
    // keep the computer awake, for as long as the film stands there.
    let mut paused_since: Option<u64> = None;
    let mut rests = false;
    // When the stream last began.
    let mut began = now_ms();
    loop {
        // Also poll: when the stream is dead nothing is played, so the
        // producer may stop pushing (its queue is full) and never ask.
        let reopen = match asked.recv_timeout(Duration::from_millis(REOPEN_INTERVAL_MS)) {
            Ok(Ask::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Ask::Reopen) => true,
            Ok(Ask::Wake) => {
                paused_since = None;
                let asleep = std::mem::take(&mut rests);
                if let Some(s) = stream.as_ref().filter(|_| asleep) {
                    began = now_ms();
                    if let Err(e) = s.play() {
                        log::warn!("audio output: the device does not go on: {e}");
                        inner.reopen.signal();
                    }
                }
                inner.reopen.try_begin(now_ms())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let now = now_ms();
                if !inner.paused.load(Ordering::Acquire) {
                    paused_since = None;
                } else if now - *paused_since.get_or_insert(now) >= REST_AFTER_MS && !rests {
                    rests = stream.as_ref().is_some_and(|s| s.pause().is_ok());
                }
                let last = inner.last_callback_ms.load(Ordering::Relaxed);
                // (What a stream that is gone asked for says nothing: else no attempt would count.)
                let called = stream.is_some() && last != NEVER && last > began;
                if called {
                    inner.reopen.works();
                }
                let quiet = now.saturating_sub(if called { last } else { began });
                if stream.is_some() && !rests && quiet > STALLED_STREAM_MS {
                    log::warn!("audio output: the stream asks for nothing any more; reopening it");
                    inner.reopen.signal();
                }
                if stream.is_some() && now >= next_look {
                    next_look = now + DEFAULT_DEVICE_POLL_MS;
                    let device = Device::now().ok().and_then(|device| device.id());
                    if device.is_some() && device != on {
                        log::info!("audio output: sound goes to another device; following it");
                        inner.reopen.signal();
                    }
                }
                inner.reopen.try_begin(now)
            }
        };
        if !reopen {
            continue;
        }
        // Free the broken stream (and its device handle) first.
        drop(stream.take());
        // What is reported from now on is about the new one: its device may be
        // gone again before it is even started.
        inner.reopen.begins();
        match open_again(inner) {
            Ok((new, device)) => {
                log::info!("audio output: the stream is there again");
                inner.request_sync();
                rests = false;
                began = now_ms();
                stream = Some(new);
                on = device;
                next_look = now_ms() + DEFAULT_DEVICE_POLL_MS;
            }
            Err(e) => {
                inner.reopen.signal();
                // One line per attempt only while they are news.
                let attempts = inner.reopen.attempts();
                if attempts <= FAST_REOPEN_ATTEMPTS || attempts.is_power_of_two() {
                    log::warn!("audio output: reopening the stream failed ({attempts}): {e}");
                }
            }
        }
    }
    drop(stream);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AudioFrame;

    /// 5.1 over HDMI is unplugged, and a stereo device takes over: what waits is remixed on its way out, and neither
    /// the clock nor what waits is touched.
    #[test]
    fn another_channel_count_is_remixed_to() {
        let clock = Arc::new(MasterClock::new());
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 6, Arc::clone(&clock));
        // (Front left and rear right.)
        let one = [0.25, 0.0, 0.0, 0.0, 0.0, 0.5];
        inner
            .push(&AudioFrame {
                pts_secs: 0.0,
                sample_rate: 48_000,
                channels: 6,
                samples: one.repeat(4_800),
            })
            .unwrap();
        let mut remix = OutputRemix::new(6, 2);
        assert!(remix.is_some() && OutputRemix::new(2, 2).is_none());
        let mut out = vec![9.0f32; 480 * 2];
        render_device(&inner, &mut remix, &mut out, 0.0);
        let want = Remixer::new(6, 2).process(&one);
        for frame in out.chunks_exact(2).skip(2) {
            let off = (frame[0] - want[0]).abs().max((frame[1] - want[1]).abs());
            assert!(off < 1e-6, "{frame:?}");
        }
        assert!((inner.buffered_secs() - 0.09).abs() < 0.001);
        assert!((clock.audio_position() - 0.01).abs() < 0.001);
    }

    /// A device that went, or another one in its place, is asked for once; what passes is only noted.
    #[test]
    fn news_of_a_device_have_the_stream_made_anew() {
        let inner = Inner::new(48_000, 48_000, 2, Arc::new(MasterClock::new()));
        let inner = Arc::new(inner);
        let tell = listen(&inner);
        tell(News::Late);
        tell(News::Trouble("nothing much".into()));
        assert!(!inner.reopen.needs_reopen());
        for news in [News::Gone, News::Changed] {
            tell(news);
            assert!(inner.reopen.needs_reopen());
            inner.reopen.begins();
        }
    }
}
