//! Jumps in a film that only comes from front to back (its server knows no
//! byte ranges) and has no index at its front that says where things are.
//!
//! A jump ahead reads on up to there; the pictures from the last key picture
//! before that place on are what is played. A jump back inside what came by
//! last is served from memory, and any other goes through the film again from
//! its beginning. One whose length nobody states may be a channel, whose past
//! is gone.

use std::collections::VecDeque;

use crate::{
    AudioTrackInfo, Demuxer, LineIndex, MediaInfo, Packet, PlayerError, Result, Spoken, TrackKind,
};

/// Most bytes of packets kept for steps back: some ten seconds of a 4K film.
const KEPT_BYTES: usize = if cfg!(any(target_os = "android", target_abi = "eabi")) {
    12 << 20
} else {
    32 << 20
};
/// Most bytes from a key picture to the place sought: beyond it the film goes
/// on from the next one instead.
const PASSED_BYTES: usize = 4 * KEPT_BYTES;
/// Times are compared with this much slack.
const EPS: f64 = 1e-3;

pub(super) struct Forward {
    of: Box<dyn Demuxer>,
    /// What it is sought by: the pictures, or the sound without any.
    sought_by: TrackKind,
    /// The packets that came last, from a key picture on.
    kept: VecDeque<Packet>,
    kept_bytes: usize,
    /// Of those, the next one to hand out: past the end while playing.
    next: usize,
    /// The latest picture (sound) read.
    read_to: f64,
    /// The way back to the beginning is open.
    whole: bool,
}

impl Forward {
    /// `length`: whether the server says how long the film is.
    pub fn new(of: Box<dyn Demuxer>, length: bool) -> Self {
        let info = of.info();
        let whole = length || info.duration_secs > 0.0;
        let sought_by = if info.video.is_some() {
            TrackKind::Video
        } else {
            TrackKind::Audio
        };
        Self {
            of,
            sought_by,
            kept: VecDeque::new(),
            kept_bytes: 0,
            next: 0,
            read_to: f64::NEG_INFINITY,
            whole,
        }
    }

    /// Whether the film can be entered at `p`.
    fn is_key(&self, p: &Packet) -> bool {
        p.kind == self.sought_by && (p.is_keyframe || p.kind == TrackKind::Audio)
    }

    /// Reads one packet and keeps it. `false` at the end.
    fn read_on(&mut self) -> Result<bool> {
        let Some(p) = self.of.next_packet()? else {
            return Ok(false);
        };
        if p.kind == self.sought_by && p.pts_secs.is_finite() {
            self.read_to = self.read_to.max(p.pts_secs);
        }
        self.kept_bytes += p.data.len();
        self.kept.push_back(p);
        while self.kept_bytes > KEPT_BYTES && self.next > 0 {
            self.forget_first_part();
        }
        Ok(true)
    }

    /// Lets go of what is kept up to the second key picture, as far as it was
    /// handed out.
    fn forget_first_part(&mut self) {
        let second = (1..self.kept.len()).find(|&i| self.is_key(&self.kept[i]));
        let upto = second.unwrap_or(self.kept.len()).min(self.next);
        let gone: usize = self.kept.drain(..upto).map(|p| p.data.len()).sum();
        self.kept_bytes -= gone;
        self.next -= upto;
    }

    fn forget(&mut self) {
        self.kept.clear();
        (self.kept_bytes, self.next) = (0, 0);
    }

    /// The last key picture at or before `time` among what is kept.
    fn entry(&self, time: f64) -> Option<usize> {
        let at = |i: &usize| self.is_key(&self.kept[*i]) && self.kept[*i].pts_secs <= time + EPS;
        (0..self.kept.len()).rev().find(at)
    }
}

impl Demuxer for Forward {
    fn info(&self) -> &MediaInfo {
        self.of.info()
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        if self.next == self.kept.len() && !self.read_on()? {
            return Ok(None);
        }
        let p = self.kept[self.next].clone();
        self.next += 1;
        Ok(Some(p))
    }

    fn seek(&mut self, time_secs: f64) -> Result<()> {
        let time = if time_secs.is_finite() {
            time_secs.max(0.0)
        } else {
            0.0
        };
        if self.entry(time).is_none() && time < self.read_to {
            if time > EPS && !self.whole {
                return Err(PlayerError::Demux(
                    "this stream has no way back to what went by".into(),
                ));
            }
            self.forget();
            self.read_to = f64::NEG_INFINITY;
            self.of.seek(0.0)?;
        }
        // What is passed on the way counts as handed out: only the part the
        // place is in is needed.
        self.next = self.entry(time).unwrap_or(self.kept.len());
        let mut entered = self.next < self.kept.len();
        while !entered || self.read_to <= time + EPS {
            if !self.read_on()? {
                break;
            }
            let last = self.kept.len() - 1;
            let p = &self.kept[last];
            if self.is_key(p) && (!entered || p.pts_secs <= time + EPS) {
                (self.next, entered) = (last, true);
            } else if !entered {
                self.next = self.kept.len();
            } else if self.kept_bytes > PASSED_BYTES {
                self.forget();
                entered = false;
            }
        }
        Ok(())
    }

    fn hold(&mut self) {
        self.of.hold();
    }

    fn needs_seek(&self) -> bool {
        self.of.needs_seek()
    }

    fn spoken(&self) -> Option<Spoken> {
        self.of.spoken()
    }

    fn line_index(&self) -> Option<std::sync::Arc<dyn LineIndex>> {
        None
    }

    fn is_live(&self) -> bool {
        self.of.is_live()
    }

    fn live_end(&self) -> Option<f64> {
        self.of.live_end()
    }

    fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
        let now = |info: &MediaInfo| info.audio.as_ref().map(|a: &AudioTrackInfo| a.track_id);
        if now(self.of.info()) == Some(track_id) {
            return Ok(());
        }
        self.of.select_audio_track(track_id)
    }

    fn select_subtitle_track(&mut self, track_id: Option<u32>) -> Result<()> {
        self.of.select_subtitle_track(track_id)
    }

    fn subtitles_beside(&mut self, track_id: Option<u32>) -> Result<()> {
        self.of.subtitles_beside(track_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// 25 pictures a second with a key picture every second, and sound.
    struct Film {
        info: MediaInfo,
        at: usize,
        secs: usize,
        bytes: usize,
        /// Where it was sought to.
        sought: Arc<Mutex<Vec<f64>>>,
    }

    impl Film {
        fn forward(secs: usize, duration: f64, bytes: usize) -> (Forward, Arc<Mutex<Vec<f64>>>) {
            let sought = Arc::<Mutex<Vec<f64>>>::default();
            let mut info = MediaInfo {
                duration_secs: duration,
                ..MediaInfo::default()
            };
            info.video = Some(crate::demux::test_util::some_video());
            let film = Self {
                info,
                at: 0,
                secs,
                bytes,
                sought: Arc::clone(&sought),
            };
            (Forward::new(Box::new(film), false), sought)
        }
    }

    impl Demuxer for Film {
        fn info(&self) -> &MediaInfo {
            &self.info
        }
        fn next_packet(&mut self) -> Result<Option<Packet>> {
            let n = self.at;
            if n >= self.secs * 50 {
                return Ok(None);
            }
            self.at += 1;
            let pts = (n / 2) as f64 / 25.0;
            Ok(Some(Packet {
                track_id: 1 + (n % 2) as u32,
                kind: [TrackKind::Video, TrackKind::Audio][n % 2],
                pts_secs: pts,
                dts_secs: pts,
                duration_secs: 0.04,
                is_keyframe: n % 50 == 0,
                data: vec![0; self.bytes],
            }))
        }
        fn seek(&mut self, time_secs: f64) -> Result<()> {
            self.sought.lock().unwrap().push(time_secs);
            self.at = 0;
            Ok(())
        }
    }

    fn first(d: &mut Forward) -> f64 {
        let p = d.next_packet().unwrap().unwrap();
        assert!(p.is_keyframe && p.kind == TrackKind::Video);
        p.pts_secs
    }

    fn play(d: &mut Forward, secs: f64) -> Vec<f64> {
        let mut pictures = Vec::new();
        while let Some(p) = d.next_packet().unwrap() {
            if p.kind == TrackKind::Video {
                pictures.push(p.pts_secs);
            }
            if p.pts_secs >= secs {
                break;
            }
        }
        pictures
    }

    #[test]
    fn everything_comes_once_and_in_order() {
        let (mut d, sought) = Film::forward(20, 0.0, 100);
        let pictures = play(&mut d, f64::INFINITY);
        let want: Vec<f64> = (0..500).map(|n| f64::from(n) / 25.0).collect();
        assert_eq!(pictures, want);
        assert!(d.next_packet().unwrap().is_none());
        assert!(sought.lock().unwrap().is_empty());
    }

    #[test]
    fn a_jump_ahead_reads_on_to_its_key_picture() {
        let (mut d, sought) = Film::forward(60, 0.0, 100);
        play(&mut d, 2.0);
        d.seek(31.5).unwrap();
        assert_eq!(first(&mut d), 31.0);
        // Exactly on one, and inside the second that is played.
        d.seek(40.0).unwrap();
        assert_eq!(first(&mut d), 40.0);
        d.seek(40.3).unwrap();
        assert_eq!(first(&mut d), 40.0);
        // Back by a few seconds: out of memory, whoever sends it.
        play(&mut d, 45.0);
        d.seek(35.9).unwrap();
        assert_eq!(first(&mut d), 35.0);
        let pictures = play(&mut d, 50.0);
        assert!(pictures
            .windows(2)
            .all(|w| (w[1] - w[0] - 0.04).abs() < 1e-9));
        assert!(sought.lock().unwrap().is_empty(), "nothing was read twice");
        // Past the end: the last key picture there is.
        d.seek(500.0).unwrap();
        assert_eq!(first(&mut d), 59.0);
        assert_eq!(play(&mut d, f64::INFINITY).last(), Some(&59.96));
    }

    #[test]
    fn a_long_way_back_begins_at_the_front_or_is_refused() {
        // Two megabytes a picture: a second is more than is kept.
        let big = 2 << 20;
        let (mut d, sought) = Film::forward(6, 6.0, big);
        play(&mut d, 4.5);
        assert!(d.kept_bytes <= KEPT_BYTES + 50 * big, "{}", d.kept_bytes);
        d.seek(1.2).unwrap();
        assert_eq!(first(&mut d), 1.0);
        assert_eq!(*sought.lock().unwrap(), [0.0]);
        // Nobody says how long it is: a channel. It goes on where it was.
        let (mut d, sought) = Film::forward(6, 0.0, big);
        let before = play(&mut d, 4.5);
        assert!(d.seek(1.2).is_err());
        assert!(sought.lock().unwrap().is_empty());
        let next = play(&mut d, 4.6)[0];
        assert!((next - before.last().unwrap() - 0.04).abs() < 1e-9);
        // Its beginning alone can be asked for (the start of playback).
        d.seek(0.0).unwrap();
        assert_eq!(first(&mut d), 0.0);
    }

    /// More than a device should hold lies between a key picture and the place.
    #[test]
    fn a_part_too_large_is_left_out() {
        let bytes = PASSED_BYTES / 30;
        let (mut d, _) = Film::forward(4, 4.0, bytes);
        d.seek(1.96).unwrap();
        assert_eq!(first(&mut d), 2.0);
        assert!(d.kept_bytes <= PASSED_BYTES + bytes);
    }

    #[test]
    fn what_is_kept_has_a_limit_while_it_plays() {
        let (mut d, _) = Film::forward(100, 0.0, 100_000);
        while let Some(_p) = d.next_packet().unwrap() {
            assert!(d.kept_bytes <= KEPT_BYTES + 50 * 100_000);
        }
        assert!(d.kept_bytes >= KEPT_BYTES / 2);
    }
}
