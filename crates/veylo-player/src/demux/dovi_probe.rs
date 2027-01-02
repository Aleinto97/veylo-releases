//! In-band Dolby Vision detection: an HEVC stream whose container says
//! nothing about Dolby Vision (no `dvcC` / `dvvC` record, MPEG-TS without
//! the DOVI descriptor, raw Annex B) but whose access units carry RPUs.
//!
//! For Profile 5 that matters before the first picture: its base layer is
//! IPT-PQ-c2, not Y'CbCr, so the decoder and the output path must know
//! (drawn as ordinary BT.2020 it comes out purple and green).
//! [`DoviProbe::wrap`] reads the source up to the first video packet,
//! takes the profile from that packet's RPU header
//! ([`crate::bitstream::dovi_rpu::RpuHeader::guessed_profile`]) into
//! [`VideoTrackInfo::dolby_vision_profile`], and hands the packets it read
//! out again in order. Streams that are not HEVC, or whose container
//! already gave the profile, are not touched.

use std::collections::VecDeque;
use veylo_base::log;

use crate::bitstream::dovi_rpu;
use crate::{Demuxer, MediaInfo, Packet, PlayerError, Result, TrackKind, VideoCodec};

/// Most packets read while looking for the first video packet (audio and
/// subtitles may come first).
const PROBE_PACKETS: usize = 256;
/// Most bytes read while looking for it.
const PROBE_BYTES: usize = 32 << 20;

/// A demuxer whose video track got its Dolby Vision profile from the
/// stream, replaying the packets read to find it.
pub struct DoviProbe {
    inner: Box<dyn Demuxer>,
    info: MediaInfo,
    buffered: VecDeque<Packet>,
    /// An error the probe met, returned once the buffered packets are out.
    error: Option<PlayerError>,
}

impl DoviProbe {
    /// `inner` itself unless its video is HEVC without a Dolby Vision
    /// profile; then a demuxer whose track carries the profile of the
    /// first video packet's RPU (when it has one; profiles 5 and 8, the
    /// single-layer ones).
    pub fn wrap(inner: Box<dyn Demuxer>) -> Box<dyn Demuxer> {
        Self::wrap_at(inner, 0.0, || ())
    }

    /// The same for a film that is gone on with `at` so many seconds: the
    /// packet looked at is the one there, which is needed anyway. `reads_on`
    /// is told when the source was sought.
    pub fn wrap_at(
        mut inner: Box<dyn Demuxer>,
        at: f64,
        reads_on: impl FnOnce(),
    ) -> Box<dyn Demuxer> {
        let Some(track) = inner.info().video.as_ref() else {
            return inner;
        };
        if track.codec != VideoCodec::Hevc || track.dolby_vision_profile.is_some() {
            return inner;
        }
        let (track_id, nal_length_size) = (track.track_id, track.nal_length_size);
        let length = inner.info().duration_secs;
        let within = at > 0.0 && (length <= 0.0 || at < length);
        if within && !inner.is_live() && inner.begins_at() <= 0.0 {
            match inner.seek(at) {
                Ok(()) => reads_on(),
                // (The player is told when it goes there itself.)
                Err(_) => _ = inner.seek(0.0),
            }
        }
        let mut buffered = VecDeque::new();
        let mut error = None;
        let mut profile = None;
        let mut bytes = 0usize;
        while buffered.len() < PROBE_PACKETS && bytes < PROBE_BYTES {
            match inner.next_packet() {
                Ok(Some(packet)) => {
                    bytes += packet.data.len();
                    let video = packet.kind == TrackKind::Video && packet.track_id == track_id;
                    if video {
                        profile = dovi_rpu::find_rpu_nal(&packet.data, nal_length_size)
                            .and_then(dovi_rpu::parse_header)
                            .map(|h| h.guessed_profile());
                    }
                    buffered.push_back(packet);
                    if video {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    error = Some(e);
                    break;
                }
            }
        }
        let mut info = inner.info().clone();
        if let (Some(p @ (5 | 8)), Some(video)) = (profile, info.video.as_mut()) {
            log::info!("Dolby Vision profile {p} found in the stream (no container record)");
            video.dolby_vision_profile = Some(p);
        }
        Box::new(Self {
            inner,
            info,
            buffered,
            error,
        })
    }
}

impl Demuxer for DoviProbe {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn key_index(&self) -> Option<super::keys::KeyIndex> {
        self.inner.key_index()
    }

    fn spoken(&self) -> Option<crate::Spoken> {
        self.inner.spoken()
    }

    fn line_index(&self) -> Option<std::sync::Arc<dyn crate::LineIndex>> {
        self.inner.line_index()
    }

    fn index_later(&self) -> Option<crate::IndexLater> {
        self.inner.index_later()
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        if let Some(packet) = self.buffered.pop_front() {
            return Ok(Some(packet));
        }
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        self.inner.next_packet()
    }

    fn seek(&mut self, time_secs: f64) -> Result<()> {
        self.buffered.clear();
        self.error = None;
        self.inner.seek(time_secs)
    }

    fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
        // Buffered packets of the previous track are skipped by the
        // player, as any read ahead of a switch.
        self.inner.select_audio_track(track_id)?;
        // The inner demuxer may know the track's real format only now.
        let info = self.inner.info();
        self.info.audio.clone_from(&info.audio);
        self.info.audio_tracks.clone_from(&info.audio_tracks);
        Ok(())
    }

    fn is_live(&self) -> bool {
        self.inner.is_live()
    }

    fn begins_at(&self) -> f64 {
        self.inner.begins_at()
    }

    fn live_begin(&self) -> Option<f64> {
        self.inner.live_begin()
    }

    fn live_end(&self) -> Option<f64> {
        self.inner.live_end()
    }

    fn quality(&self) -> Option<u64> {
        self.inner.quality()
    }

    fn holes(&self) -> Vec<(f64, f64)> {
        self.inner.holes()
    }
    fn reserves(&self) -> Vec<std::sync::Arc<crate::demux::Reserve>> {
        self.inner.reserves()
    }

    fn select_subtitle_track(&mut self, track_id: Option<u32>) -> Result<()> {
        self.inner.select_subtitle_track(track_id)
    }

    fn subtitles_beside(&mut self, track_id: Option<u32>) -> Result<()> {
        self.inner.subtitles_beside(track_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HdrMetadata, VideoTrackInfo};

    /// A demuxer over a list of packets.
    struct List {
        info: MediaInfo,
        packets: VecDeque<Packet>,
        seeks: usize,
    }

    impl Demuxer for List {
        fn info(&self) -> &MediaInfo {
            &self.info
        }
        fn next_packet(&mut self) -> Result<Option<Packet>> {
            Ok(self.packets.pop_front())
        }
        fn seek(&mut self, _: f64) -> Result<()> {
            self.seeks += 1;
            Ok(())
        }
    }

    /// A probe wrapped around `inner` whatever its video is.
    impl DoviProbe {
        pub(crate) fn around(inner: Box<dyn Demuxer>) -> Box<dyn Demuxer> {
            Box::new(Self {
                info: inner.info().clone(),
                inner,
                buffered: VecDeque::new(),
                error: None,
            })
        }
    }

    fn track(codec: VideoCodec, profile: Option<u8>) -> VideoTrackInfo {
        VideoTrackInfo {
            track_id: 1,
            codec,
            width: 1920,
            height: 1080,
            fps: 24.0,
            timescale: 1000,
            duration_secs: 10.0,
            extra_data: Vec::new(),
            nal_length_size: 0,
            color_space: None,
            color_range: None,
            transfer: None,
            hdr_metadata: HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            dolby_vision_profile: profile,
            dolby_vision_base: None,
        }
    }

    fn packet(track_id: u32, kind: TrackKind, pts: f64, data: Vec<u8>) -> Packet {
        Packet {
            track_id,
            kind,
            pts_secs: pts,
            dts_secs: pts,
            duration_secs: 0.04,
            is_keyframe: true,
            data,
        }
    }

    /// An Annex B access unit: a slice NAL unit, then `rpu` when given.
    fn access_unit(rpu: Option<&[u8]>) -> Vec<u8> {
        let mut out = vec![0, 0, 0, 1, 0x26, 0x01, 0xaf, 0x10];
        if let Some(rpu) = rpu {
            out.extend([0, 0, 0, 1]);
            out.extend(rpu);
        }
        out
    }

    /// The libdovi profile 5 and profile 8.1 RPUs of the parser's tests.
    fn rpu(p5: bool) -> Vec<u8> {
        if p5 {
            dovi_rpu::tests::p5_rpu_nal()
        } else {
            dovi_rpu::tests::p81_rpu_nal()
        }
    }

    fn source(video: VideoTrackInfo, first_video: Vec<u8>) -> Box<List> {
        Box::new(List {
            info: MediaInfo {
                video: Some(video),
                ..Default::default()
            },
            packets: VecDeque::from([
                packet(2, TrackKind::Audio, 0.0, vec![1, 2, 3]),
                packet(1, TrackKind::Video, 0.0, first_video),
                packet(2, TrackKind::Audio, 0.02, vec![4]),
                packet(1, TrackKind::Video, 0.04, access_unit(None)),
            ]),
            seeks: 0,
        })
    }

    fn drain(d: &mut dyn Demuxer) -> Vec<(u32, f64)> {
        std::iter::from_fn(|| d.next_packet().unwrap())
            .map(|p| (p.track_id, p.pts_secs))
            .collect()
    }

    const ORDER: [(u32, f64); 4] = [(2, 0.0), (1, 0.0), (2, 0.02), (1, 0.04)];

    #[test]
    fn profile5_rpu_marks_the_track_and_every_packet_comes_out() {
        let rpu = rpu(true);
        let mut d = DoviProbe::wrap(source(
            track(VideoCodec::Hevc, None),
            access_unit(Some(&rpu)),
        ));
        assert_eq!(
            d.info().video.as_ref().unwrap().dolby_vision_profile,
            Some(5)
        );
        assert_eq!(drain(d.as_mut()), ORDER);
    }

    #[test]
    fn profile8_rpu_marks_the_track() {
        let rpu = rpu(false);
        let d = DoviProbe::wrap(source(
            track(VideoCodec::Hevc, None),
            access_unit(Some(&rpu)),
        ));
        assert_eq!(
            d.info().video.as_ref().unwrap().dolby_vision_profile,
            Some(8)
        );
    }

    #[test]
    fn plain_hevc_stays_plain_and_seeking_drops_the_buffer() {
        let mut d = DoviProbe::wrap(source(track(VideoCodec::Hevc, None), access_unit(None)));
        assert_eq!(d.info().video.as_ref().unwrap().dolby_vision_profile, None);
        d.seek(0.0).unwrap();
        // The test source does not rewind: what is left after the probe.
        assert_eq!(drain(d.as_mut()), [(2, 0.02), (1, 0.04)]);
    }

    #[test]
    fn other_codecs_and_known_profiles_are_not_probed() {
        let rpu = rpu(true);
        for t in [
            track(VideoCodec::H264, None),
            track(VideoCodec::Hevc, Some(8)),
        ] {
            let profile = t.dolby_vision_profile;
            let mut d = DoviProbe::wrap(source(t, access_unit(Some(&rpu))));
            assert_eq!(
                d.info().video.as_ref().unwrap().dolby_vision_profile,
                profile
            );
            assert_eq!(drain(d.as_mut()), ORDER);
        }
    }
}
