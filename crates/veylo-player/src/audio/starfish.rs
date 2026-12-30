//! LG televisions: the sound goes to the pipeline that shows the picture
//! (`hwdec::starfish`), which keeps the two together.
//!
//! Dolby Digital (Plus) goes as it is in the file, so the television or its
//! soundbar decodes it, surround and Atmos included. Veylo decodes it all the
//! same: its own samples keep the time, and they are what is heard when the
//! sound is changed on the way (another speed, volume or a sound effect), as
//! for every other codec: a mix in PCM.
//!
//! A thread keeps a short run of sound in the pipeline. What a callback on a
//! sound card learns from the card's latency it learns from the pipeline's own
//! position, so the master clock follows what is heard there too.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use veylo_base::log;

use super::{ac3, AudioDspSettings, Inner};
use crate::hwdec::starfish::payload::{Sound, PCM_CHANNELS, PCM_RATE};
use crate::hwdec::starfish::{AudioFed, AudioFeeder};
use crate::{AudioCodec, AudioTrackInfo, Packet, PlayerError, Result};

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
    /// The stream's own sound where the television decodes it.
    own: Mutex<Own>,
}

#[derive(Default)]
struct Own {
    /// What the track is, when the television takes it.
    sound: Option<Sound>,
    /// Packets not handed over yet: when, how long and what.
    packets: VecDeque<(f64, f64, Vec<u8>)>,
    /// Packets in a row that are not what the television was promised.
    refused: u32,
}

/// Packets kept at most, far more than are ever decoded ahead.
const PACKETS_MAX: usize = 2048;
/// Refused packets in a row (half a second) after which the track goes as
/// Veylo decodes it: one is damage, all of them another format.
const REFUSED_MOST: u32 = 16;

/// What the television decodes of the stream's own sound.
fn sound_of(track: &AudioTrackInfo) -> Option<Sound> {
    if track.sample_rate != PCM_RATE {
        return None;
    }
    match track.codec {
        AudioCodec::Ac3 => Some(Sound::Ac3),
        AudioCodec::Eac3 => Some(Sound::Eac3 {
            channels: track.channels,
        }),
        _ => None,
    }
}

impl Own {
    /// Takes a packet of the track for the television.
    fn take(&mut self, packet: &Packet) {
        let Some(sound) = self.sound else {
            return;
        };
        let info = ac3::packet_info(&packet.data)
            .filter(|i| packet.pts_secs.is_finite() && i.sample_rate == PCM_RATE);
        let Some(info) = info else {
            // Cut or damaged: Veylo's decoder copes with that, a gap here.
            self.refused += 1;
            if self.refused >= REFUSED_MOST {
                log::warn!("audio output: the television cannot take this track, sent as PCM");
                self.sound = None;
                self.packets.clear();
            }
            return;
        };
        self.refused = 0;
        // The sound of a disc in 7.1 is Dolby Digital Plus by name: 5.1 in
        // Dolby Digital, and an extension that the television would take for
        // another stream. The 5.1 is whole by itself.
        let data = if info.eac3 {
            packet.data.to_vec()
        } else {
            self.sound = Some(Sound::Ac3);
            ac3::ac3_alone(&packet.data)
        };
        if self.sound != Some(sound) {
            self.packets.clear();
        }
        if self.packets.len() < PACKETS_MAX {
            self.packets.push_back((packet.pts_secs, info.secs, data));
        }
    }
}

impl Control {
    fn own(&self) -> std::sync::MutexGuard<'_, Own> {
        self.own.lock().unwrap_or_else(|p| p.into_inner())
    }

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
    inner: Arc<Inner>,
    feeder: Arc<AudioFeeder>,
    control: Arc<Control>,
    thread: Option<JoinHandle<()>>,
}

impl StarfishStream {
    /// `None` when no picture's pipeline is there to take the sound.
    pub(super) fn open(inner: Arc<Inner>) -> Result<Option<Self>> {
        let Some(feeder) = AudioFeeder::open() else {
            return Ok(None);
        };
        let feeder = Arc::new(feeder);
        let control = Arc::new(Control::default());
        let (shared, mix, way) = (
            Arc::clone(&control),
            Arc::clone(&inner),
            Arc::clone(&feeder),
        );
        let thread = std::thread::Builder::new()
            .name("veylo-audio-out".into())
            .spawn(move || run(&mix, &way, &shared))
            .map_err(|e| PlayerError::Audio(format!("starfish: {e}")))?;
        Ok(Some(Self {
            inner,
            feeder,
            control,
            thread: Some(thread),
        }))
    }

    /// Seconds of sound the pipeline has and did not play yet.
    pub(super) fn lead(&self) -> f64 {
        self.feeder.lead()
    }

    /// A pause began or ended.
    pub(super) fn wake(&self) {
        self.control.wake();
    }

    /// The track the sound is of.
    pub(super) fn set_track(&self, track: &AudioTrackInfo) {
        let mut own = self.control.own();
        own.sound = sound_of(track);
        own.refused = 0;
        own.packets.clear();
        // At once: the pipeline is about to load for it.
        self.feeder.set_sound(chosen(&self.inner, &own), true);
        drop(own);
        self.control.wake();
    }

    /// A packet of that track, on its way to Veylo's own decoder.
    pub(super) fn push_packet(&self, packet: &Packet) {
        let mut own = self.control.own();
        let before = own.sound;
        own.take(packet);
        if own.sound != before {
            // Mostly before the pipeline loads; else it loads again.
            self.feeder.set_sound(chosen(&self.inner, &own), false);
        }
    }

    /// A seek: the next sound belongs elsewhere.
    pub(super) fn restart(&self) {
        self.control.own().packets.clear();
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

/// Whether the sound is to be heard as it is in the file.
fn untouched(inner: &Inner) -> bool {
    !inner.is_muted()
        && inner.volume() == 1.0
        && inner.clock.speed() == 1.0
        && inner.dsp() == AudioDspSettings::default()
}

/// What the sound goes as.
fn chosen(inner: &Inner, own: &Own) -> Sound {
    own.sound.filter(|_| untouched(inner)).unwrap_or_default()
}

/// Hands over what belongs before `until`; `false`: this output is done.
fn hand_over(feeder: &AudioFeeder, control: &Control, until: f64, delay: f64) -> bool {
    loop {
        let mut own = control.own();
        let due = own.packets.front().filter(|p| p.0 + delay < until);
        let Some((pts, secs, data)) = due else {
            drop(own);
            feeder.fill_to(until);
            return true;
        };
        match feeder.feed_packet(Some((data, pts + delay, *secs))) {
            AudioFed::Taken => {
                own.packets.pop_front();
            }
            AudioFed::Gone => return false,
            AudioFed::Later => {
                drop(own);
                if control.stop.load(Ordering::Acquire) || control.restart.load(Ordering::Acquire) {
                    return true;
                }
                control.nap(NAP);
            }
        }
    }
}

fn run(inner: &Inner, feeder: &AudioFeeder, control: &Control) {
    let mut block = vec![0.0f32; BLOCK_FRAMES * PCM_CHANNELS];
    let mut pcm: Vec<i16> = Vec::with_capacity(block.len());
    let block_time = Duration::from_secs_f64(BLOCK_FRAMES as f64 / f64::from(PCM_RATE));
    while !control.stop.load(Ordering::Acquire) {
        if control.restart.swap(false, Ordering::AcqRel) {
            feeder.restart();
        }
        let sound = {
            let own = control.own();
            let sound = chosen(inner, &own);
            feeder.set_sound(sound, false);
            sound
        };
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
        if sound != Sound::Pcm {
            let until = media + BLOCK_FRAMES as f64 / f64::from(PCM_RATE);
            let going = if until.is_finite() {
                hand_over(feeder, control, until, inner.delay())
            } else {
                // Nothing decoded: silence, as slowly as it is needed.
                control.nap(NAP);
                feeder.feed_packet(None) != AudioFed::Gone
            };
            if !going {
                log::info!("audio output: another one took over the pipeline");
                return;
            }
            continue;
        }
        // (The packets of what goes as PCM.)
        control
            .own()
            .packets
            .retain(|p| media.is_nan() || p.0 + p.1 >= media);
        to_pcm(&block, &mut pcm);
        if media.is_nan() {
            control.nap(NAP);
        }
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

    #[test]
    fn dolby_digital_goes_as_it_is() {
        let mut t = AudioTrackInfo {
            track_id: 1,
            codec: AudioCodec::Eac3,
            sample_rate: 48_000,
            channels: 6,
            extra_data: Vec::new(),
            duration_secs: 0.0,
            lang: String::new(),
            title: String::new(),
            default: true,
            forced: false,
            pcm_format: None,
        };
        assert_eq!(sound_of(&t), Some(Sound::Eac3 { channels: 6 }));
        t.codec = AudioCodec::Ac3;
        assert_eq!(sound_of(&t), Some(Sound::Ac3));
        t.sample_rate = 44_100;
        assert_eq!(sound_of(&t), None);
        t.codec = AudioCodec::Aac;
        t.sample_rate = 48_000;
        assert_eq!(sound_of(&t), None, "goes as PCM");
    }

    #[test]
    fn the_silent_frames_are_what_they_say() {
        for (sound, eac3) in [(Sound::Ac3, false), (Sound::Eac3 { channels: 6 }, true)] {
            let frame = sound.silence().unwrap();
            let info = ac3::packet_info(frame).unwrap();
            assert_eq!((info.eac3, info.sample_rate), (eac3, PCM_RATE));
            assert!((info.secs - crate::hwdec::starfish::payload::SILENCE_SECS).abs() < 1e-9);
            assert!(ac3::packet_info(&frame[..700]).is_none(), "cut");
            let two = [frame, frame].concat();
            assert!((ac3::packet_info(&two).unwrap().secs - 0.064).abs() < 1e-9);
            let mut decoder = ac3::Ac3Decoder::new();
            for f in decoder.decode(frame, 0.0).unwrap() {
                assert!(f.samples.iter().all(|s| s.abs() < 1e-4));
            }
        }
        assert!(Sound::Pcm.silence().is_none());
    }

    fn packet(pts_secs: f64, data: &[u8]) -> Packet {
        Packet {
            track_id: 1,
            kind: crate::TrackKind::Audio,
            pts_secs,
            dts_secs: pts_secs,
            duration_secs: 0.032,
            is_keyframe: true,
            data: data.to_vec(),
        }
    }

    #[test]
    fn a_disc_71_goes_as_its_dolby_digital() {
        let ac3 = Sound::Ac3.silence().unwrap();
        let eac3 = Sound::Eac3 { channels: 6 }.silence().unwrap();
        let mut extension = eac3.to_vec();
        extension[2] = (extension[2] & 0x3f) | 0x40;
        let mut own = Own {
            sound: Some(Sound::Eac3 { channels: 8 }),
            ..Own::default()
        };
        for i in 0..10 {
            let disc = [ac3, &extension].concat();
            own.take(&packet(f64::from(i) * 0.032, &disc));
        }
        assert_eq!(own.sound, Some(Sound::Ac3));
        assert_eq!(own.packets.len(), 10);
        assert!(own.packets.iter().all(|p| p.2 == ac3));
        // The Dolby Digital Plus of a stream stays whole.
        let mut own = Own {
            sound: Some(Sound::Eac3 { channels: 8 }),
            ..Own::default()
        };
        let stream = [eac3, &extension].concat();
        own.take(&packet(0.0, &stream));
        assert_eq!(own.sound, Some(Sound::Eac3 { channels: 8 }));
        assert_eq!(own.packets[0].2, stream);
    }

    #[test]
    fn a_track_the_television_cannot_take_goes_as_pcm() {
        let ac3 = Sound::Ac3.silence().unwrap();
        let mut own = Own {
            sound: Some(Sound::Ac3),
            ..Own::default()
        };
        // Damage here and there is a gap.
        for _ in 0..3 * REFUSED_MOST {
            own.take(&packet(0.0, &ac3[..500]));
            own.take(&packet(0.0, ac3));
        }
        assert_eq!(own.sound, Some(Sound::Ac3));
        for _ in 0..REFUSED_MOST {
            own.take(&packet(0.0, &[7; 1000]));
        }
        assert_eq!(own.sound, None);
        assert!(own.packets.is_empty());
    }
}
