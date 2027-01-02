//! [`DualSourceDemuxer`]: plays a stream whose picture and sound live at two
//! separate sources (adaptive streams, trailers, add-on streams with an
//! `audioUrl`).
//!
//! The video source supplies the picture, subtitles, chapters and any audio
//! tracks it embeds. The audio source's tracks are listed after remapping
//! their ids by [`AUDIO_TRACK_OFFSET`], so they never collide with the video
//! source's ids, and its selected track starts as the playing one. Packets
//! from both sources are merged in decode order (DTS, falling back to PTS).
//!
//! A failing audio source does not end playback: the picture goes on
//! without it (with a warning) and the next seek tries the audio again.

use crate::{AudioTrackInfo, Demuxer, MediaInfo, Packet, Result, TrackKind};
use veylo_base::log;

/// Added to every track id of the audio source in the merged
/// [`MediaInfo::audio_tracks`] and in its packets.
pub const AUDIO_TRACK_OFFSET: u32 = 0x2000_0000;

/// One input of a [`DualSourceDemuxer`] with a single packet of look-ahead.
struct Source {
    demuxer: Box<dyn Demuxer>,
    peeked: Option<Packet>,
    eof: bool,
}

impl Source {
    fn new(demuxer: Box<dyn Demuxer>) -> Self {
        Self {
            demuxer,
            peeked: None,
            eof: false,
        }
    }

    fn reset(&mut self) {
        self.peeked = None;
        self.eof = false;
    }

    /// Fills `peeked` with the next packet that `keep` accepts (after `map`).
    fn fill(&mut self, keep: impl Fn(&Packet) -> bool, map: impl Fn(&mut Packet)) -> Result<()> {
        while self.peeked.is_none() && !self.eof {
            match self.demuxer.next_packet()? {
                Some(mut p) if keep(&p) => {
                    map(&mut p);
                    self.peeked = Some(p);
                }
                Some(_) => {}
                None => self.eof = true,
            }
        }
        Ok(())
    }
}

/// The time a packet is ordered by: DTS when finite, else PTS, else first.
fn order_key(p: &Packet) -> f64 {
    if p.dts_secs.is_finite() {
        p.dts_secs
    } else if p.pts_secs.is_finite() {
        p.pts_secs
    } else {
        f64::NEG_INFINITY
    }
}

fn listed_track(info: &MediaInfo, track_id: u32) -> Option<AudioTrackInfo> {
    let mut tracks = info.audio_tracks.iter().chain(&info.audio);
    tracks.find(|t| t.track_id == track_id).cloned()
}

fn remap(track: &AudioTrackInfo) -> AudioTrackInfo {
    AudioTrackInfo {
        track_id: track.track_id.wrapping_add(AUDIO_TRACK_OFFSET),
        ..track.clone()
    }
}

/// Merges a video source and a separate audio source into one [`Demuxer`].
pub struct DualSourceDemuxer {
    video: Source,
    audio: Source,
    info: MediaInfo,
    /// The playing audio comes from the audio source (else from the video's
    /// embedded tracks).
    external: bool,
    /// Order key of the last packet handed out.
    position: Option<f64>,
    /// After switching to the audio source mid-play, its packets before this
    /// time were already covered and are dropped.
    audio_skip_before: Option<f64>,
    /// The audio source failed: playback goes on with the picture alone
    /// until a seek brings the audio back.
    audio_failed: bool,
}

impl DualSourceDemuxer {
    pub fn new(video: Box<dyn Demuxer>, audio: Box<dyn Demuxer>) -> Self {
        let v = video.info();
        let a = audio.info();
        let durations = [v.duration_secs, a.duration_secs];
        let duration_secs = durations
            .into_iter()
            .filter(|d| d.is_finite() && *d > 0.0)
            .fold(0.0, f64::max);

        let external_tracks: Vec<AudioTrackInfo> = if a.audio_tracks.is_empty() {
            a.audio.iter().map(remap).collect()
        } else {
            a.audio_tracks.iter().map(remap).collect()
        };
        let external_selected = a
            .audio
            .as_ref()
            .map(remap)
            .or_else(|| external_tracks.iter().find(|t| t.default).cloned())
            .or_else(|| external_tracks.first().cloned());
        let external = external_selected.is_some();

        let mut audio_tracks = external_tracks;
        audio_tracks.extend(v.audio_tracks.iter().cloned());
        let info = MediaInfo {
            duration_secs,
            video: v.video.clone(),
            audio: external_selected.or_else(|| v.audio.clone()),
            audio_tracks,
            subtitle_tracks: v.subtitle_tracks.clone(),
            chapters: v.chapters.clone(),
        };
        Self {
            video: Source::new(video),
            audio: Source::new(audio),
            info,
            external,
            position: None,
            audio_skip_before: None,
            audio_failed: false,
        }
    }

    /// Whether the separate audio source failed and playback continues
    /// without it (until a seek manages to bring it back).
    pub fn external_audio_failed(&self) -> bool {
        self.audio_failed
    }

    /// Takes the audio source out after an error: the picture plays on.
    fn drop_audio(&mut self, e: &crate::PlayerError) {
        if !self.audio_failed {
            log::warn!("dual: the separate audio source failed ({e}); playing on without it");
        }
        self.audio_failed = true;
        self.audio.peeked = None;
        self.audio.eof = true;
    }

    /// Makes the listed track `track_id` the selected one, with what its
    /// demuxer knows of it now (`fresh`: HLS and DASH learn a track's real
    /// format only once it is selected).
    fn select_listed(&mut self, track_id: u32, fresh: Option<AudioTrackInfo>) {
        let mut listed = self.info.audio_tracks.iter_mut();
        self.info.audio = listed.find(|t| t.track_id == track_id).map(|t| {
            if let Some(fresh) = fresh {
                *t = fresh;
            }
            t.clone()
        });
    }

    /// The playing audio comes from the separate audio source.
    pub fn external_audio_active(&self) -> bool {
        self.external
    }

    fn fill(&mut self) -> Result<()> {
        let external = self.external;
        self.video
            .fill(|p| !(external && p.kind == TrackKind::Audio), |_| {})?;
        if external && !self.audio_failed {
            let skip = self.audio_skip_before;
            let filled = self.audio.fill(
                |p| {
                    p.kind == TrackKind::Audio
                        && skip.is_none_or(|t| {
                            let end = p.pts_secs + p.duration_secs.max(0.0);
                            !end.is_finite() || end > t
                        })
                },
                |p| p.track_id = p.track_id.wrapping_add(AUDIO_TRACK_OFFSET),
            );
            if let Err(e) = filled {
                self.drop_audio(&e);
            }
            if self.audio.peeked.is_some() {
                self.audio_skip_before = None;
            }
        }
        Ok(())
    }
}

impl Demuxer for DualSourceDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn key_index(&self) -> Option<super::keys::KeyIndex> {
        self.video.demuxer.key_index()
    }

    fn spoken(&self) -> Option<crate::Spoken> {
        self.video.demuxer.spoken()
    }

    fn line_index(&self) -> Option<std::sync::Arc<dyn crate::LineIndex>> {
        self.video.demuxer.line_index()
    }

    fn index_later(&self) -> Option<crate::IndexLater> {
        self.video.demuxer.index_later()
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        self.fill()?;
        let take_audio = match (&self.video.peeked, &self.audio.peeked) {
            (Some(v), Some(a)) => order_key(a) < order_key(v),
            (None, Some(_)) => true,
            _ => false,
        };
        let packet = if take_audio {
            self.audio.peeked.take()
        } else {
            self.video.peeked.take()
        };
        if let Some(p) = &packet {
            let key = order_key(p);
            if key.is_finite() {
                self.position = Some(self.position.map_or(key, |pos| pos.max(key)));
            }
        }
        Ok(packet)
    }

    fn seek(&mut self, time_secs: f64) -> Result<()> {
        self.video.reset();
        self.audio.reset();
        self.audio_skip_before = None;
        self.position = Some(time_secs);
        if !self.external {
            return self.video.demuxer.seek(time_secs);
        }
        // Two independent sources (typically two remote files): seek them
        // concurrently so the network round trips overlap. The video
        // source's error wins, as it did when they ran one after the other.
        let (video, audio) = (&mut self.video.demuxer, &mut self.audio.demuxer);
        let (v, a) = std::thread::scope(|scope| {
            let audio_seek = scope.spawn(move || audio.seek(time_secs));
            let v = video.seek(time_secs);
            let a = audio_seek
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            (v, a)
        });
        v?;
        match a {
            Ok(()) => {
                if self.audio_failed {
                    log::info!("dual: the separate audio source is back after the seek");
                }
                self.audio_failed = false;
            }
            Err(e) => self.drop_audio(&e),
        }
        Ok(())
    }

    fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
        if track_id >= AUDIO_TRACK_OFFSET {
            self.audio
                .demuxer
                .select_audio_track(track_id - AUDIO_TRACK_OFFSET)?;
            let was_external = self.external;
            self.external = true;
            let fresh = listed_track(self.audio.demuxer.info(), track_id - AUDIO_TRACK_OFFSET);
            self.select_listed(track_id, fresh.as_ref().map(remap));
            // Embedded audio already peeked from the video source is no longer wanted.
            if self
                .video
                .peeked
                .as_ref()
                .is_some_and(|p| p.kind == TrackKind::Audio)
            {
                self.video.peeked = None;
            }
            if !was_external {
                // The audio source sat idle while embedded audio played:
                // bring it to where playback is.
                self.audio.reset();
                if let Some(pos) = self.position {
                    self.audio.demuxer.seek(pos)?;
                    self.audio_skip_before = Some(pos);
                }
            }
        } else {
            self.video.demuxer.select_audio_track(track_id)?;
            self.external = false;
            self.audio.peeked = None;
            self.audio_skip_before = None;
            let fresh = listed_track(self.video.demuxer.info(), track_id);
            self.select_listed(track_id, fresh);
        }
        Ok(())
    }

    fn select_subtitle_track(&mut self, track_id: Option<u32>) -> Result<()> {
        if self
            .video
            .peeked
            .as_ref()
            .is_some_and(|p| p.kind == TrackKind::Subtitle)
        {
            self.video.peeked = None;
        }
        self.video.demuxer.select_subtitle_track(track_id)
    }

    fn subtitles_beside(&mut self, track_id: Option<u32>) -> Result<()> {
        self.video.demuxer.subtitles_beside(track_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demux::open_file;
    use crate::demux::test_util::{ffmpeg_sample, remove};
    use crate::{AudioCodec, PlayerError, SubtitleCodec, SubtitleTrackInfo};

    fn audio_track(id: u32, default: bool) -> AudioTrackInfo {
        AudioTrackInfo {
            track_id: id,
            codec: AudioCodec::Aac,
            sample_rate: 48_000,
            channels: 2,
            extra_data: Vec::new(),
            duration_secs: 0.0,
            lang: String::new(),
            title: format!("track {id}"),
            default,
            forced: false,
            pcm_format: None,
        }
    }

    fn packet(track_id: u32, kind: TrackKind, pts: f64, dts: f64, dur: f64) -> Packet {
        Packet {
            track_id,
            kind,
            pts_secs: pts,
            dts_secs: dts,
            duration_secs: dur,
            is_keyframe: true,
            data: vec![1],
        }
    }

    /// Synthetic demuxer: every track is a list of packets; it emits the
    /// selected ones (video, selected audio, selected subtitle) in DTS order.
    struct Mock {
        info: MediaInfo,
        packets: Vec<Packet>,
        next: usize,
        audio: Option<u32>,
        subtitle: Option<u32>,
        seeks: std::sync::Arc<std::sync::Mutex<Vec<f64>>>,
    }

    impl Mock {
        fn new(info: MediaInfo, mut packets: Vec<Packet>) -> Self {
            packets.sort_by(|a, b| order_key(a).total_cmp(&order_key(b)));
            let audio = info.audio.as_ref().map(|t| t.track_id);
            Self {
                info,
                packets,
                next: 0,
                audio,
                subtitle: None,
                seeks: Default::default(),
            }
        }
    }

    impl Demuxer for Mock {
        fn info(&self) -> &MediaInfo {
            &self.info
        }
        fn next_packet(&mut self) -> Result<Option<Packet>> {
            while let Some(p) = self.packets.get(self.next) {
                self.next += 1;
                let keep = match p.kind {
                    TrackKind::Video => true,
                    TrackKind::Audio => Some(p.track_id) == self.audio,
                    TrackKind::Subtitle => Some(p.track_id) == self.subtitle,
                };
                if keep {
                    return Ok(Some(p.clone()));
                }
            }
            Ok(None)
        }
        fn seek(&mut self, time_secs: f64) -> Result<()> {
            self.seeks.lock().unwrap().push(time_secs);
            self.next = self
                .packets
                .iter()
                .position(|p| p.pts_secs >= time_secs - 1e-9)
                .unwrap_or(self.packets.len());
            Ok(())
        }
        fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
            let t = self
                .info
                .audio_tracks
                .iter()
                .find(|t| t.track_id == track_id)
                .cloned()
                .ok_or_else(|| PlayerError::Demux(format!("no audio track {track_id}")))?;
            self.audio = Some(track_id);
            self.info.audio = Some(t);
            Ok(())
        }
        fn select_subtitle_track(&mut self, track_id: Option<u32>) -> Result<()> {
            self.subtitle = track_id;
            Ok(())
        }
    }

    /// Video source: track 1 video every 0.1 s (dts lagging pts by 0.1),
    /// embedded audio track 2 every 0.1 s, subtitle track 3 every 0.5 s.
    fn video_mock(duration: f64, embedded_audio: bool) -> Mock {
        let n = (duration / 0.1).round() as usize;
        let mut packets = Vec::new();
        for i in 0..n {
            let t = i as f64 * 0.1;
            packets.push(packet(1, TrackKind::Video, t + 0.1, t, 0.1));
            if embedded_audio {
                packets.push(packet(2, TrackKind::Audio, t, t, 0.1));
            }
            if i % 5 == 0 {
                packets.push(packet(3, TrackKind::Subtitle, t, t, 0.5));
            }
        }
        let tracks = if embedded_audio {
            vec![audio_track(2, true)]
        } else {
            Vec::new()
        };
        let info = MediaInfo {
            duration_secs: duration,
            video: None,
            audio: tracks.first().cloned(),
            audio_tracks: tracks,
            subtitle_tracks: vec![SubtitleTrackInfo {
                track_id: 3,
                codec: SubtitleCodec::Srt,
                lang: "eng".into(),
                title: String::new(),
                default: false,
                forced: false,
                extra_data: Vec::new(),
            }],
            chapters: Vec::new(),
        };
        Mock::new(info, packets)
    }

    /// Audio source: tracks 1 and 2, packets every 0.05 s (offset by 0.025).
    fn audio_mock(duration: f64) -> Mock {
        let n = (duration / 0.05).round() as usize;
        let mut packets = Vec::new();
        for i in 0..n {
            let t = i as f64 * 0.05 + 0.025;
            packets.push(packet(1, TrackKind::Audio, t, t, 0.05));
            packets.push(packet(2, TrackKind::Audio, t, t, 0.05));
        }
        let tracks = vec![audio_track(1, true), audio_track(2, false)];
        let info = MediaInfo {
            duration_secs: duration,
            audio: tracks.first().cloned(),
            audio_tracks: tracks,
            ..MediaInfo::default()
        };
        Mock::new(info, packets)
    }

    fn drain(d: &mut dyn Demuxer) -> Vec<Packet> {
        let mut out = Vec::new();
        while let Some(p) = d.next_packet().unwrap() {
            out.push(p);
        }
        out
    }

    fn assert_ordered(packets: &[Packet]) {
        for w in packets.windows(2) {
            assert!(
                order_key(&w[0]) <= order_key(&w[1]) + 1e-9,
                "out of order: {:?} then {:?}",
                (w[0].kind, w[0].dts_secs),
                (w[1].kind, w[1].dts_secs)
            );
        }
    }

    /// Where the merged stream changes source (external audio vs the video
    /// source), the order keys never go backwards. Within one source the
    /// container order is kept as is (Matroska `dts_secs` is the PTS, so
    /// B-frame video is not monotonic on its own).
    fn assert_merged(packets: &[Packet]) {
        let external = |p: &Packet| p.track_id >= AUDIO_TRACK_OFFSET;
        for w in packets.windows(2) {
            if external(&w[0]) != external(&w[1]) {
                assert!(
                    order_key(&w[0]) <= order_key(&w[1]) + 1e-9,
                    "merged out of order: {:?} then {:?}",
                    (w[0].kind, w[0].dts_secs),
                    (w[1].kind, w[1].dts_secs)
                );
            }
        }
        let audio: Vec<f64> = packets
            .iter()
            .filter(|p| external(p))
            .map(order_key)
            .collect();
        assert!(audio.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn merges_info() {
        let d = DualSourceDemuxer::new(Box::new(video_mock(2.0, true)), Box::new(audio_mock(3.0)));
        let info = d.info();
        assert_eq!(info.duration_secs, 3.0);
        let ids: Vec<u32> = info.audio_tracks.iter().map(|t| t.track_id).collect();
        assert_eq!(ids, vec![AUDIO_TRACK_OFFSET + 1, AUDIO_TRACK_OFFSET + 2, 2]);
        assert_eq!(
            info.audio.as_ref().unwrap().track_id,
            AUDIO_TRACK_OFFSET + 1
        );
        assert_eq!(info.subtitle_tracks.len(), 1);
        assert!(d.external_audio_active());
    }

    #[test]
    fn interleaves_in_decode_order() {
        let mut d =
            DualSourceDemuxer::new(Box::new(video_mock(2.0, true)), Box::new(audio_mock(2.0)));
        d.select_subtitle_track(Some(3)).unwrap();
        let packets = drain(&mut d);
        assert_ordered(&packets);
        let video = packets
            .iter()
            .filter(|p| p.kind == TrackKind::Video)
            .count();
        let subs = packets
            .iter()
            .filter(|p| p.kind == TrackKind::Subtitle)
            .count();
        let audio: Vec<_> = packets
            .iter()
            .filter(|p| p.kind == TrackKind::Audio)
            .collect();
        assert_eq!(video, 20);
        assert_eq!(subs, 4);
        assert_eq!(audio.len(), 40);
        assert!(
            audio.iter().all(|p| p.track_id == AUDIO_TRACK_OFFSET + 1),
            "no embedded audio"
        );
    }

    #[test]
    fn falls_back_to_pts_when_dts_missing() {
        let mut v = video_mock(1.0, false);
        for p in &mut v.packets {
            p.dts_secs = f64::NAN;
        }
        v.packets.sort_by(|a, b| a.pts_secs.total_cmp(&b.pts_secs));
        let mut d = DualSourceDemuxer::new(Box::new(v), Box::new(audio_mock(1.0)));
        let packets = drain(&mut d);
        for w in packets.windows(2) {
            let k = |p: &Packet| {
                if p.dts_secs.is_finite() {
                    p.dts_secs
                } else {
                    p.pts_secs
                }
            };
            assert!(k(&w[0]) <= k(&w[1]) + 1e-9);
        }
        // Subtitles start disabled.
        assert_eq!(packets.len(), 10 + 20);
    }

    #[test]
    fn seeks_both_sources() {
        let v = video_mock(4.0, true);
        let a = audio_mock(4.0);
        let (vs, as_) = (v.seeks.clone(), a.seeks.clone());
        let mut d = DualSourceDemuxer::new(Box::new(v), Box::new(a));
        for _ in 0..10 {
            d.next_packet().unwrap();
        }
        d.seek(2.5).unwrap();
        assert_eq!(*vs.lock().unwrap(), vec![2.5]);
        assert_eq!(*as_.lock().unwrap(), vec![2.5]);
        let first = d.next_packet().unwrap().unwrap();
        assert!(
            order_key(&first) >= 2.4,
            "resumed near the seek point: {first:?}"
        );
        let rest = drain(&mut d);
        assert_ordered(&rest);
        assert!(rest
            .iter()
            .any(|p| p.kind == TrackKind::Audio && p.pts_secs > 3.9));
        assert!(rest
            .iter()
            .any(|p| p.kind == TrackKind::Video && p.dts_secs > 3.8));
    }

    #[test]
    fn switches_between_external_and_embedded_audio() {
        let mut d =
            DualSourceDemuxer::new(Box::new(video_mock(6.0, true)), Box::new(audio_mock(6.0)));
        let mut seen = Vec::new();
        while seen.len() < 30 {
            seen.push(d.next_packet().unwrap().unwrap());
        }
        // Second external track.
        d.select_audio_track(AUDIO_TRACK_OFFSET + 2).unwrap();
        assert_eq!(
            d.info().audio.as_ref().unwrap().track_id,
            AUDIO_TRACK_OFFSET + 2
        );
        let mut after_second = Vec::new();
        while after_second.len() < 30 {
            after_second.push(d.next_packet().unwrap().unwrap());
        }
        // Embedded track.
        d.select_audio_track(2).unwrap();
        assert!(!d.external_audio_active());
        assert_eq!(d.info().audio.as_ref().unwrap().track_id, 2);
        let mut embedded = Vec::new();
        while embedded.len() < 30 {
            embedded.push(d.next_packet().unwrap().unwrap());
        }
        let switch_back_at = embedded.last().map(order_key).unwrap();
        // Back to the first external track.
        d.select_audio_track(AUDIO_TRACK_OFFSET + 1).unwrap();
        assert!(d.external_audio_active());
        let back = drain(&mut d);

        let audio_ids = |ps: &[Packet]| -> Vec<u32> {
            ps.iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .map(|p| p.track_id)
                .collect()
        };
        assert!(audio_ids(&seen)
            .iter()
            .all(|&id| id == AUDIO_TRACK_OFFSET + 1));
        let second = audio_ids(&after_second);
        assert!(!second.is_empty());
        assert!(second.iter().all(|&id| id == AUDIO_TRACK_OFFSET + 2));
        let emb = audio_ids(&embedded);
        assert!(!emb.is_empty());
        assert!(emb.iter().all(|&id| id == 2), "{emb:?}");
        let b = audio_ids(&back);
        assert!(!b.is_empty());
        assert!(b.iter().all(|&id| id == AUDIO_TRACK_OFFSET + 1));
        // The audio source caught up with playback rather than replaying from
        // where it was idled.
        let first_back = back.iter().find(|p| p.kind == TrackKind::Audio).unwrap();
        assert!(
            first_back.pts_secs + first_back.duration_secs > switch_back_at - 1e-9,
            "{first_back:?} vs {switch_back_at}"
        );
        assert_ordered(&back);
        assert!(d.select_audio_track(AUDIO_TRACK_OFFSET + 9).is_err());
        assert!(d.select_audio_track(9).is_err());
    }

    #[test]
    fn audio_shorter_than_video() {
        let mut d =
            DualSourceDemuxer::new(Box::new(video_mock(3.0, false)), Box::new(audio_mock(1.0)));
        let packets = drain(&mut d);
        assert_ordered(&packets);
        assert_eq!(
            packets
                .iter()
                .filter(|p| p.kind == TrackKind::Video)
                .count(),
            30
        );
        assert_eq!(
            packets
                .iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .count(),
            20
        );
        assert_eq!(d.next_packet().unwrap(), None);
    }

    #[test]
    fn video_shorter_than_audio() {
        let mut d =
            DualSourceDemuxer::new(Box::new(video_mock(1.0, false)), Box::new(audio_mock(3.0)));
        let packets = drain(&mut d);
        assert_ordered(&packets);
        assert_eq!(
            packets
                .iter()
                .filter(|p| p.kind == TrackKind::Video)
                .count(),
            10
        );
        assert_eq!(
            packets
                .iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .count(),
            60
        );
        assert_eq!(d.next_packet().unwrap(), None);
    }

    #[test]
    fn audio_source_without_tracks_keeps_embedded() {
        let empty = Mock::new(MediaInfo::default(), Vec::new());
        let mut d = DualSourceDemuxer::new(Box::new(video_mock(1.0, true)), Box::new(empty));
        assert!(!d.external_audio_active());
        assert_eq!(d.info().audio.as_ref().unwrap().track_id, 2);
        let packets = drain(&mut d);
        assert_eq!(
            packets
                .iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .count(),
            10
        );
    }

    fn video_only_args(duration: &'static str) -> Vec<&'static str> {
        vec![
            "-f", "lavfi", "-i", duration, "-c:v", "libx264", "-g", "10", "-bf", "2", "-pix_fmt",
            "yuv420p", "-an",
        ]
    }

    fn audio_only_args(source: &'static str) -> Vec<&'static str> {
        vec![
            "-f", "lavfi", "-i", source, "-vn", "-c:a", "aac", "-ac", "2",
        ]
    }

    fn check_real_pair(
        video_name: &str,
        audio_name: &str,
        video_len: &'static str,
        audio_len: &'static str,
    ) {
        let Some(vp) = ffmpeg_sample(video_name, &video_only_args(video_len)) else {
            return;
        };
        let Some(ap) = ffmpeg_sample(audio_name, &audio_only_args(audio_len)) else {
            remove(&vp);
            return;
        };
        let video = open_file(&vp).unwrap();
        let audio = open_file(&ap).unwrap();
        assert!(video.info().audio_tracks.is_empty());
        assert!(audio.info().video.is_none());
        let audio_id = audio.info().audio.as_ref().unwrap().track_id;
        let mut d = DualSourceDemuxer::new(video, audio);
        assert!(d.info().video.is_some());
        assert_eq!(
            d.info().audio.as_ref().unwrap().track_id,
            audio_id + AUDIO_TRACK_OFFSET
        );
        let packets = drain(&mut d);
        assert_merged(&packets);
        let v_end = packets
            .iter()
            .filter(|p| p.kind == TrackKind::Video)
            .map(|p| p.pts_secs + p.duration_secs)
            .fold(0.0, f64::max);
        let a_end = packets
            .iter()
            .filter(|p| p.kind == TrackKind::Audio)
            .map(|p| p.pts_secs + p.duration_secs)
            .fold(0.0, f64::max);
        let want_v: f64 = video_len.rsplit('=').next().unwrap().parse().unwrap();
        let want_a: f64 = audio_len.rsplit('=').next().unwrap().parse().unwrap();
        assert!((v_end - want_v).abs() < 0.2, "video ends at {v_end}");
        assert!((a_end - want_a).abs() < 0.2, "audio ends at {a_end}");

        d.seek(1.0).unwrap();
        let after = drain(&mut d);
        assert_merged(&after);
        let first_v = after.iter().find(|p| p.kind == TrackKind::Video).unwrap();
        let first_a = after.iter().find(|p| p.kind == TrackKind::Audio).unwrap();
        assert!(first_v.is_keyframe);
        assert!(
            (0.5..=1.05).contains(&first_v.pts_secs),
            "video resumes at {}",
            first_v.pts_secs
        );
        assert!(
            (0.5..=1.05).contains(&first_a.pts_secs),
            "audio resumes at {}",
            first_a.pts_secs
        );
        remove(&vp);
        remove(&ap);
    }

    #[test]
    fn ffmpeg_mp4_video_with_shorter_m4a_audio() {
        check_real_pair(
            "dual_video.mp4",
            "dual_audio.m4a",
            "testsrc=size=160x120:rate=25:duration=3",
            "sine=frequency=440:sample_rate=48000:duration=2",
        );
    }

    #[test]
    fn ffmpeg_mkv_video_with_longer_mka_audio() {
        check_real_pair(
            "dual_video.mkv",
            "dual_audio.mka",
            "testsrc=size=160x120:rate=25:duration=2",
            "sine=frequency=440:sample_rate=48000:duration=3",
        );
    }

    #[test]
    fn ffmpeg_mkv_embedded_and_external_audio() {
        let mut args = crate::demux::test_util::h264_aac_args();
        args.splice(args.len() - 1.., ["-shortest"]);
        let Some(vp) = ffmpeg_sample("dual_embedded.mkv", &args) else {
            return;
        };
        let Some(ap) = ffmpeg_sample(
            "dual_external.mka",
            &audio_only_args("sine=frequency=880:sample_rate=48000:duration=2"),
        ) else {
            remove(&vp);
            return;
        };
        let video = open_file(&vp).unwrap();
        let embedded_id = video.info().audio.as_ref().unwrap().track_id;
        let mut d = DualSourceDemuxer::new(video, open_file(&ap).unwrap());
        assert_eq!(d.info().audio_tracks.len(), 2);
        let mut first = Vec::new();
        for _ in 0..40 {
            first.push(d.next_packet().unwrap().unwrap());
        }
        assert!(first
            .iter()
            .filter(|p| p.kind == TrackKind::Audio)
            .all(|p| p.track_id >= AUDIO_TRACK_OFFSET));
        d.select_audio_track(embedded_id).unwrap();
        let rest = drain(&mut d);
        assert_merged(&first);
        let audio: Vec<_> = rest.iter().filter(|p| p.kind == TrackKind::Audio).collect();
        assert!(!audio.is_empty());
        assert!(audio.iter().all(|p| p.track_id == embedded_id));
        remove(&vp);
        remove(&ap);
    }

    /// An audio source whose network fails after `left` packets.
    struct Flaky {
        inner: Mock,
        left: usize,
    }

    impl Demuxer for Flaky {
        fn info(&self) -> &MediaInfo {
            self.inner.info()
        }
        fn next_packet(&mut self) -> Result<Option<Packet>> {
            if self.left == 0 {
                return Err(PlayerError::Network("audio host: connection reset".into()));
            }
            self.left -= 1;
            self.inner.next_packet()
        }
        fn seek(&mut self, time_secs: f64) -> Result<()> {
            if self.left == 0 {
                return Err(PlayerError::Network("audio host: connection reset".into()));
            }
            self.inner.seek(time_secs)
        }
        fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
            self.inner.select_audio_track(track_id)
        }
        fn select_subtitle_track(&mut self, track_id: Option<u32>) -> Result<()> {
            self.inner.select_subtitle_track(track_id)
        }
    }

    #[test]
    fn failing_external_audio_leaves_the_picture_playing() {
        let audio = Flaky {
            inner: audio_mock(4.0),
            left: 10,
        };
        let mut d = DualSourceDemuxer::new(Box::new(video_mock(4.0, false)), Box::new(audio));
        let all = drain(&mut d);
        assert!(d.external_audio_failed());
        let video = all.iter().filter(|p| p.kind == TrackKind::Video).count();
        assert_eq!(video, 40, "every video packet still arrives");
        let audio = all.iter().filter(|p| p.kind == TrackKind::Audio).count();
        assert!(audio <= 10, "{audio}");
        // A seek with the audio still failing keeps the video going.
        d.seek(1.0).unwrap();
        let rest = drain(&mut d);
        assert!(rest
            .iter()
            .any(|p| p.kind == TrackKind::Video && p.dts_secs > 3.8));
        assert!(d.external_audio_failed());
    }
}
