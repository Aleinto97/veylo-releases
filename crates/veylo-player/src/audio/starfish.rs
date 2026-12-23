//! LG televisions: the mix goes, as PCM, to the pipeline that shows the
//! picture (`hwdec::starfish`), which keeps the two together.
//!
//! A thread keeps a short run of sound in the pipeline. What a callback on a
//! sound card learns from the card's latency it learns from the pipeline's own
//! position, so the master clock follows what is heard there too.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use super::Inner;
use crate::hwdec::starfish::payload::{PCM_CHANNELS, PCM_RATE};
use crate::hwdec::starfish::{AudioFed, AudioFeeder};
use crate::{PlayerError, Result};

/// Sound handed over ahead of its time: volume and mute answer this late, and
/// a busy moment of the television is covered by as much.
const LEAD_SECS: f64 = 0.8;
/// With less than this left and nothing decoded, silence goes instead: the
/// pipeline would hold the picture for its sound.
const DRY_SECS: f64 = 0.10;
/// Frames per block (~21 ms).
const BLOCK_FRAMES: usize = 1024;
const NAP: Duration = Duration::from_millis(10);

#[derive(Default)]
struct Control {
    stop: AtomicBool,
    restart: AtomicBool,
    lock: Mutex<()>,
    changed: Condvar,
}

impl Control {
    fn wake(&self) {
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.changed.notify_all();
    }

    fn nap(&self, time: Duration) {
        let held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        if !self.stop.load(Ordering::Acquire) {
            let _ = self.changed.wait_timeout(held, time);
        }
    }
}

pub(super) struct StarfishStream {
    control: Arc<Control>,
    thread: Option<JoinHandle<()>>,
}

impl StarfishStream {
    /// `None` when no picture's pipeline is there to take the sound.
    pub(super) fn open(inner: Arc<Inner>) -> Result<Option<Self>> {
        let Some(feeder) = AudioFeeder::open() else {
            return Ok(None);
        };
        let control = Arc::new(Control::default());
        let shared = Arc::clone(&control);
        let thread = std::thread::Builder::new()
            .name("veylo-audio-out".into())
            .spawn(move || run(&inner, &feeder, &shared))
            .map_err(|e| PlayerError::Audio(format!("starfish: {e}")))?;
        Ok(Some(Self {
            control,
            thread: Some(thread),
        }))
    }

    /// A pause began or ended.
    pub(super) fn wake(&self) {
        self.control.wake();
    }

    /// A seek: the next sound belongs elsewhere.
    pub(super) fn restart(&self) {
        self.control.restart.store(true, Ordering::Release);
        self.control.wake();
    }
}

impl Drop for StarfishStream {
    fn drop(&mut self) {
        self.control.stop.store(true, Ordering::Release);
        self.control.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Whether a block goes now, `lead` seconds being on their way already.
fn due(lead: f64, decoded: bool) -> bool {
    lead < if decoded { LEAD_SECS } else { DRY_SECS }
}

fn to_pcm(from: &[f32], to: &mut Vec<i16>) {
    to.clear();
    to.extend(
        from.iter()
            .map(|s| (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16),
    );
}

fn run(inner: &Inner, feeder: &AudioFeeder, control: &Control) {
    let mut block = vec![0.0f32; BLOCK_FRAMES * PCM_CHANNELS];
    let mut pcm: Vec<i16> = Vec::with_capacity(block.len());
    let block_time = Duration::from_secs_f64(BLOCK_FRAMES as f64 / f64::from(PCM_RATE));
    while !control.stop.load(Ordering::Acquire) {
        if control.restart.swap(false, Ordering::AcqRel) {
            feeder.restart();
        }
        if inner.paused.load(Ordering::Acquire) {
            feeder.prime();
            control.nap(Duration::from_millis(100));
            continue;
        }
        let lead = feeder.lead();
        if !due(lead, inner.buffered_secs() > 0.0) {
            control.nap(block_time / 2);
            continue;
        }
        if !inner.render(&mut block, lead) {
            // The clock is held (buffering): so is the pipeline.
            control.nap(NAP);
            continue;
        }
        let media = f64::from_bits(inner.block_pts.load(Ordering::Relaxed));
        to_pcm(&block, &mut pcm);
        loop {
            match feeder.feed(&pcm, media) {
                AudioFed::Taken => break,
                AudioFed::Gone => {
                    log::info!("audio output: another one took over the pipeline");
                    return;
                }
                AudioFed::Later => {}
            }
            // What was taken for another place than the coming one is of no
            // use any more.
            if control.stop.load(Ordering::Acquire) || control.restart.load(Ordering::Acquire) {
                break;
            }
            control.nap(NAP);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_goes_ahead_and_silence_only_when_it_runs_dry() {
        assert!(due(0.2, true));
        assert!(!due(LEAD_SECS + 0.01, true));
        assert!(!due(0.2, false), "decoded sound may still come");
        assert!(due(0.05, false));
    }

    #[test]
    fn samples_become_sixteen_bit() {
        let mut out = Vec::new();
        to_pcm(&[0.0, 1.0, -1.0, 2.0, 0.5], &mut out);
        assert_eq!(out, [0, 32767, -32767, 32767, 16384]);
    }
}
