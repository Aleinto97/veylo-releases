//! Drivers shared by the fuzz targets. Each takes arbitrary bytes and
//! exercises one entry point the way the player does, ignoring errors:
//! only panics, hangs and runaway allocation are findings.

use std::io::Cursor;

use veylo_player::audio::AudioDecoder;
use veylo_player::bitstream::{self, av1, dovi_rpu, h264, h264_dpb, hevc, hevc_dpb, vp9};
use veylo_player::demux;
use veylo_player::stills::KeyPictures;
use veylo_player::subs::{self, SubtitleEngine};
use veylo_player::swdec::{
    Av1Decoder, H264Decoder, HevcDecoder, Mpeg2Decoder, Mpeg4Decoder, Vc1Decoder, Vp8Decoder,
    Vp9Decoder,
};
use veylo_player::{
    Demuxer, Packet, SubtitleCodec, TrackKind, VideoCodec, VideoDecoder, VideoTrackInfo,
};

/// Packets one input may produce before the demuxer counts as stuck.
const MAX_PACKETS: usize = 200_000;

fn drain(d: &mut dyn Demuxer) {
    for n in 0.. {
        assert!(n < MAX_PACKETS, "endless packets");
        match d.next_packet() {
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
}

/// Open, drain, seek around, drain again, switch tracks, drain.
pub fn exercise_demuxer(mut d: Box<dyn Demuxer>) {
    let duration = d.info().duration_secs;
    drain(&mut *d);
    let span = if duration.is_finite() && duration > 0.0 {
        duration
    } else {
        4.0
    };
    for t in [0.0, span * 0.5, span, span * 3.0, -1.0, 1e12, f64::NAN] {
        let _ = d.seek(t);
        drain(&mut *d);
    }
    let _ = d.select_audio_track(u32::MAX);
    let _ = d.select_subtitle_track(Some(u32::MAX));
    drain(&mut *d);
}

pub fn demux_any(data: &[u8]) {
    if let Ok(d) = demux::open_reader(Box::new(Cursor::new(data.to_vec()))) {
        exercise_demuxer(d);
    }
}

/// Any container, and every sound in it through its decoder: AAC, AC-3, DTS, TrueHD, Opus, PCM.
pub fn audio_any(data: &[u8]) {
    let open = || demux::open_reader(Box::new(Cursor::new(data.to_vec())));
    let Ok(first) = open() else {
        return;
    };
    for track in first.info().audio_tracks.clone() {
        let (Ok(mut d), Ok(mut decoder)) = (open(), AudioDecoder::new(&track)) else {
            continue;
        };
        let _ = d.select_audio_track(track.track_id);
        for n in 0.. {
            assert!(n < MAX_PACKETS, "endless packets");
            match d.next_packet() {
                Ok(Some(p)) if p.kind == TrackKind::Audio && p.track_id == track.track_id => {
                    for frame in decoder.decode(&p).unwrap_or_default() {
                        assert!(
                            frame.samples.iter().all(|s| s.is_finite()),
                            "{:?}",
                            track.codec
                        );
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
    }
}

/// A DASH manifest and the list of segments each of its qualities comes to.
pub fn dash_manifest(data: &[u8]) {
    if let Ok(mpd) = demux::dash_mpd::parse_mpd(&String::from_utf8_lossy(data)) {
        for period in &mpd.periods {
            for set in &period.adaptation_sets {
                for one in &set.representations {
                    let _ = demux::dash_mpd::expand_segments(&mpd, period, set, one);
                }
            }
        }
    }
}

/// An HLS playlist, of either kind.
pub fn hls_playlist(data: &[u8]) {
    let base = demux::hls::Location::Path("/nowhere/list.m3u8".into());
    let _ = demux::hls::parse_playlist(&String::from_utf8_lossy(data), &base);
}

/// Dolby Vision's side data, one unit after another through the same parser.
pub fn dolby_vision_rpu(data: &[u8]) {
    let mut parser = dovi_rpu::RpuParser::new();
    for unit in data.split(|&b| b == 0xA5) {
        if let Ok(rpu) = parser.parse(unit) {
            let reshape = rpu.reshape();
            for v in [0.0, 0.3, 0.9999, 1.0, f32::NAN] {
                let _ = reshape.apply([v; 3]);
            }
            let _ = (reshape.peak_nits(), reshape.hdr_metadata());
        }
        let _ = parser.to_profile81(unit);
    }
}

pub fn demux_mp4(data: &[u8]) {
    if let Ok(d) = demux::mp4::Mp4Demuxer::open_reader(Box::new(Cursor::new(data.to_vec()))) {
        exercise_demuxer(Box::new(d));
    }
}

pub fn demux_mkv(data: &[u8]) {
    if let Ok(d) = demux::mkv::MkvDemuxer::open_reader(Box::new(Cursor::new(data.to_vec()))) {
        exercise_demuxer(Box::new(d));
    }
}

pub fn demux_ts(data: &[u8]) {
    if let Ok(d) = demux::ts::TsDemuxer::open_reader(Box::new(Cursor::new(data.to_vec()))) {
        exercise_demuxer(Box::new(d));
    }
    if let Ok(d) = demux::ts::TsDemuxer::open_segment(data.to_vec().into(), true) {
        exercise_demuxer(Box::new(d));
    }
}

pub fn demux_flv(data: &[u8]) {
    if let Ok(d) = demux::flv::FlvDemuxer::open_reader(Box::new(Cursor::new(data.to_vec()))) {
        exercise_demuxer(Box::new(d));
    }
}

pub fn demux_wav(data: &[u8]) {
    if let Ok(d) = demux::wav::WavDemuxer::open_reader(Box::new(Cursor::new(data.to_vec()))) {
        exercise_demuxer(Box::new(d));
    }
}

/// An Annex B stream through our own decoder of H.264.
pub fn h264_pictures(data: &[u8]) {
    let open = |track: &VideoTrackInfo| -> Option<Box<dyn VideoDecoder>> {
        Some(Box::new(H264Decoder::new(track).ok()?))
    };
    // (Where three planes are made apart each has a first slice: so some streams are cut at every third of them.)
    let together = if data.len().is_multiple_of(3) { 3 } else { 1 };
    let begun = std::cell::Cell::new(0);
    let packets = annexb(data, |nal| {
        let kind = nal.first().map_or(0, |b| b & 31);
        let first = matches!(kind, 1 | 2 | 5) && nal.get(1).is_some_and(|b| b & 0x80 != 0);
        begun.set(begun.get() + usize::from(first));
        ((1..=5).contains(&kind), first && begun.get() % together == 0)
    });
    pictures(VideoCodec::H264, packets, open);
}
/// And one through that of HEVC.
pub fn hevc_pictures(data: &[u8]) {
    let open = |track: &VideoTrackInfo| -> Option<Box<dyn VideoDecoder>> {
        Some(Box::new(HevcDecoder::new(track).ok()?))
    };
    let packets = annexb(data, |nal| {
        let slice = nal.first().is_some_and(|b| b >> 1 & 63 < 32);
        (slice, nal.get(2).is_some_and(|b| b & 0x80 != 0))
    });
    pictures(VideoCodec::Hevc, packets, open);
}
/// Packets, each after its length, four bytes, the lowest first.
fn told(mut data: &[u8]) -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    while let Some((long, rest)) = data.split_first_chunk::<4>() {
        let long = u32::from_le_bytes(*long) as usize;
        let (packet, rest) = rest.split_at(long.min(rest.len()));
        packets.push(packet.to_vec());
        data = rest;
    }
    packets
}
/// Packets ([`told`]) through our own decoder of VP9.
pub fn vp9_pictures(data: &[u8]) {
    let open = |track: &VideoTrackInfo| -> Option<Box<dyn VideoDecoder>> {
        Some(Box::new(Vp9Decoder::new(track).ok()?))
    };
    pictures(VideoCodec::Vp9, told(data), open);
}
/// Through that of VP8.
pub fn vp8_pictures(data: &[u8]) {
    let open = |track: &VideoTrackInfo| -> Option<Box<dyn VideoDecoder>> {
        Some(Box::new(Vp8Decoder::new(track).ok()?))
    };
    pictures(VideoCodec::Unknown("vp8".into()), told(data), open);
}
/// JPEG, PNG and WebP, as the app reads posters; and what comes out of it written again.
pub fn web_pictures(data: &[u8]) {
    use veylo_player::swdec::pictures::read;
    // (The first byte says how large it is wanted.)
    let Some((first, data)) = data.split_first() else {
        return;
    };
    let most = usize::from(*first) * 4 + 1;
    let Some(picture) = read(data, |size, _| size.map(|n| n.min(most))) else {
        return;
    };
    let same = read(&picture.as_png(), |size, _| size);
    assert_eq!(same.as_ref(), Some(&picture), "a PNG says something else");
    let jpeg = read(&picture.as_jpeg(*first), |size, _| size).expect("a JPEG");
    assert_eq!((jpeg.wide, jpeg.high), (picture.wide, picture.high));
}
/// Through that of MPEG-2 and MPEG-1.
pub fn mpeg2_pictures(data: &[u8]) {
    let open = |track: &VideoTrackInfo| -> Option<Box<dyn VideoDecoder>> {
        Some(Box::new(Mpeg2Decoder::new(track).ok()?))
    };
    pictures(VideoCodec::Unknown("mpeg2".into()), told(data), open);
}
/// Through that of MPEG-4.
pub fn mpeg4_pictures(data: &[u8]) {
    let open = |track: &VideoTrackInfo| -> Option<Box<dyn VideoDecoder>> {
        Some(Box::new(Mpeg4Decoder::new(track).ok()?))
    };
    pictures(VideoCodec::Unknown("mpeg4".into()), told(data), open);
}
/// Through that of VC-1, after four bytes: those a file has of Windows Media Video 9, or zeros where the
/// stream says it all itself.
pub fn vc1_pictures(data: &[u8]) {
    let Some((config, data)) = data.split_first_chunk::<4>() else {
        return;
    };
    let file = *config != [0; 4];
    let name = if file { "wmv3" } else { "vc1" };
    let track = VideoTrackInfo {
        width: 176,
        height: 144,
        extra_data: if file { config.to_vec() } else { Vec::new() },
        ..track(VideoCodec::Unknown(name.into()))
    };
    let open = |track: &VideoTrackInfo| -> Option<Box<dyn VideoDecoder>> {
        Some(Box::new(Vc1Decoder::new(track).ok()?))
    };
    pictures_of(track, told(data), open);
}
/// And through that of AV1.
pub fn av1_pictures(data: &[u8]) {
    let open = |track: &VideoTrackInfo| -> Option<Box<dyn VideoDecoder>> {
        Some(Box::new(Av1Decoder::new(track).ok()?))
    };
    pictures(VideoCodec::Av1, told(data), open);
}
/// The packets of an Annex B stream. `kind` says of a unit whether it is a slice, and whether then the
/// first one of a picture.
fn annexb(data: &[u8], kind: impl Fn(&[u8]) -> (bool, bool)) -> Vec<Vec<u8>> {
    // A packet is a picture: it ends before the first slice of the next one and what comes before it.
    let mut packets: Vec<Vec<u8>> = vec![Vec::new()];
    let mut slices = false;
    for nal in bitstream::split_annexb_nals(data) {
        let (slice, first) = kind(nal);
        if slices && (first || !slice) {
            packets.push(Vec::new());
            slices = false;
        }
        slices |= slice;
        if let Some(packet) = packets.last_mut() {
            packet.extend_from_slice(&[0, 0, 0, 1]);
            packet.extend_from_slice(nal);
        }
    }
    packets
}
/// A track of which nothing is known but its codec.
fn track(codec: VideoCodec) -> VideoTrackInfo {
    VideoTrackInfo {
        track_id: 1,
        codec,
        width: 0,
        height: 0,
        fps: 25.0,
        timescale: 1000,
        duration_secs: 0.0,
        extra_data: Vec::new(),
        nal_length_size: 0,
        color_space: None,
        color_range: None,
        transfer: None,
        hdr_metadata: Default::default(),
        sar: (1, 1),
        rotation_deg: 0,
        dolby_vision_profile: None,
        dolby_vision_base: None,
    }
}
/// A stream through a decoder, with a jump at the end of it, and its key pictures alone.
fn pictures(
    codec: VideoCodec,
    packets: Vec<Vec<u8>>,
    open: impl Fn(&VideoTrackInfo) -> Option<Box<dyn VideoDecoder>>,
) {
    pictures_of(track(codec), packets, open);
}
fn pictures_of(
    track: VideoTrackInfo,
    packets: Vec<Vec<u8>>,
    open: impl Fn(&VideoTrackInfo) -> Option<Box<dyn VideoDecoder>>,
) {
    let Some(mut decoder) = open(&track) else {
        return;
    };
    let packet = |(i, data): (usize, &Vec<u8>)| Packet {
        track_id: 1,
        kind: TrackKind::Video,
        pts_secs: i as f64 / 25.0,
        dts_secs: i as f64 / 25.0,
        duration_secs: 0.04,
        is_keyframe: false,
        data: data.clone(),
    };
    let packets: Vec<Packet> = packets.iter().enumerate().map(packet).collect();
    for packet in &packets {
        let _ = decoder.decode(packet);
    }
    let _ = decoder.flush();
    let _ = decoder.reset();
    decoder.set_seek_floor(Some(packets.len() as f64 / 50.0));
    for packet in &packets[packets.len() / 3..] {
        let _ = decoder.decode(packet);
    }
    let _ = decoder.flush();
    if let Ok(mut stills) = KeyPictures::new(&track) {
        for packet in &packets {
            let _ = stills.small(&packet.data, 160);
        }
    }
}

/// An Annex B stream through SPS/PPS/slice parsing and the DPB, keeping
/// parameter sets by id like a decoder does.
pub fn h264_stream(data: &[u8]) {
    let mut sps_list: Vec<h264::Sps> = Vec::new();
    let mut pps_list: Vec<h264::Pps> = Vec::new();
    let mut dpb = h264_dpb::Dpb::new();
    for (i, nal) in bitstream::split_annexb_nals(data).into_iter().enumerate() {
        let Ok(parsed) = h264::ParsedNal::new(nal) else {
            continue;
        };
        let kind = parsed.header.nal_unit_type;
        match kind {
            h264::NAL_SPS => {
                if let Ok(sps) = h264::Sps::parse(&parsed.rbsp) {
                    sps_list.retain(|s| s.seq_parameter_set_id != sps.seq_parameter_set_id);
                    sps_list.push(sps);
                }
            }
            h264::NAL_PPS => {
                let Ok((_, sps_id)) = h264::Pps::peek_ids(&parsed.rbsp) else {
                    continue;
                };
                if let Some(sps) = sps_list.iter().find(|s| s.seq_parameter_set_id == sps_id) {
                    if let Ok(pps) = h264::Pps::parse(&parsed.rbsp, sps) {
                        pps_list.retain(|p| p.pic_parameter_set_id != pps.pic_parameter_set_id);
                        pps_list.push(pps);
                    }
                }
            }
            h264::NAL_SLICE | h264::NAL_SLICE_IDR => {
                let Ok((_, pps_id)) = h264::SliceHeader::peek_pps_id(&parsed.rbsp) else {
                    continue;
                };
                let Some(pps) = pps_list.iter().find(|p| p.pic_parameter_set_id == pps_id) else {
                    continue;
                };
                let Some(sps) = sps_list
                    .iter()
                    .find(|s| s.seq_parameter_set_id == pps.seq_parameter_set_id)
                else {
                    continue;
                };
                let Ok(sh) = h264::SliceHeader::parse(
                    &parsed.rbsp,
                    kind,
                    parsed.header.nal_ref_idc,
                    sps,
                    pps,
                ) else {
                    continue;
                };
                if let Ok((cur, _)) = dpb.begin_picture(sps, &sh) {
                    let _ = dpb.ref_pic_lists(&cur, &sh);
                    let _ = dpb.end_picture(cur, i as u32, i as f64);
                }
            }
            _ => {}
        }
    }
    let _ = dpb.flush();
}

pub fn hevc_stream(data: &[u8]) {
    let mut sps_list: Vec<hevc::Sps> = Vec::new();
    let mut pps_list: Vec<hevc::Pps> = Vec::new();
    let mut dpb = hevc_dpb::HevcDpb::new();
    let mut prev: Option<hevc::SliceSegmentHeader> = None;
    for (i, nal) in bitstream::split_annexb_nals(data).into_iter().enumerate() {
        let Ok(parsed) = hevc::ParsedNal::new(nal) else {
            continue;
        };
        let kind = parsed.header.nal_unit_type;
        match kind {
            hevc::NAL_VPS => {
                let _ = hevc::Vps::parse(&parsed.rbsp);
            }
            hevc::NAL_SPS => {
                if let Ok(sps) = hevc::Sps::parse(&parsed.rbsp) {
                    sps_list.retain(|s| s.sps_seq_parameter_set_id != sps.sps_seq_parameter_set_id);
                    sps_list.push(sps);
                }
            }
            hevc::NAL_PPS => {
                let Ok((_, sps_id)) = hevc::Pps::peek_ids(&parsed.rbsp) else {
                    continue;
                };
                if let Some(sps) = sps_list
                    .iter()
                    .find(|s| s.sps_seq_parameter_set_id == sps_id)
                {
                    if let Ok(pps) = hevc::Pps::parse(&parsed.rbsp, sps) {
                        pps_list
                            .retain(|p| p.pps_pic_parameter_set_id != pps.pps_pic_parameter_set_id);
                        pps_list.push(pps);
                    }
                }
            }
            hevc::NAL_PREFIX_SEI | hevc::NAL_SUFFIX_SEI => {
                let _ = hevc::sei_hdr_metadata(nal);
                let _ = hevc::sei_dynamic_hdr_metadata(nal);
            }
            0..=9 | 16..=21 => {
                let Ok((_, pps_id)) = hevc::SliceSegmentHeader::peek_pps_id(&parsed.rbsp, kind)
                else {
                    continue;
                };
                let Some(pps) = pps_list
                    .iter()
                    .find(|p| p.pps_pic_parameter_set_id == pps_id)
                else {
                    continue;
                };
                let Some(sps) = sps_list
                    .iter()
                    .find(|s| s.sps_seq_parameter_set_id == pps.pps_seq_parameter_set_id)
                else {
                    continue;
                };
                let Ok(sh) = hevc::SliceSegmentHeader::parse(
                    &parsed.rbsp,
                    &parsed.header,
                    sps,
                    pps,
                    prev.as_ref(),
                ) else {
                    continue;
                };
                if sh.first_slice_segment_in_pic_flag {
                    if let Ok((Some(cur), _)) = dpb.begin_picture(sps, &sh) {
                        let _ = dpb.ref_pic_lists(&cur, &sh);
                        let _ = dpb.end_picture(cur, i as u32, i as f64);
                    }
                }
                prev = Some(sh);
            }
            _ => {}
        }
    }
    let _ = dpb.flush();
}

/// A temporal unit of OBUs, or raw payloads when the framing is invalid.
pub fn av1_stream(data: &[u8]) {
    let mut parser = av1::Av1Parser::new();
    let _ = av1::Av1SequenceHeader::parse(data);
    let _ = av1::parse_metadata_hdr(data);
    let _ = av1::parse_metadata_dynamic_hdr(data);
    let Ok(obus) = av1::split_obus(data) else {
        return;
    };
    for obu in obus {
        match obu.obu_type {
            av1::OBU_SEQUENCE_HEADER => {
                let _ = parser.set_sequence_header(obu.payload);
            }
            av1::OBU_FRAME_HEADER | av1::OBU_FRAME | av1::OBU_REDUNDANT_FRAME_HEADER => {
                if let Ok(h) =
                    parser.parse_frame_header(obu.payload, obu.temporal_id, obu.spatial_id)
                {
                    let _ = av1::Av1TileGroup::parse(obu.payload, &h);
                    parser.finish_frame(&h);
                }
            }
            av1::OBU_TILE_GROUP => {}
            av1::OBU_METADATA => {
                let _ = av1::parse_metadata_hdr(obu.payload);
                let _ = av1::parse_metadata_dynamic_hdr(obu.payload);
            }
            _ => {}
        }
    }
}

pub fn vp9_headers(data: &[u8]) {
    for frame in vp9::split_vp9_superframe(data) {
        if let Ok(h) = vp9::Vp9FrameHeader::parse(frame) {
            let _ = (h.is_keyframe(), h.lossless(), h.color.color_signal());
            for segment in 0..8 {
                let _ = h.segment_dequant(segment);
            }
        }
    }
}

pub fn sei_and_nal_framing(data: &[u8]) {
    let _ = bitstream::parse_sei_hdr_metadata(data);
    let _ = bitstream::parse_sei_dynamic_hdr_metadata(data);
    let _ = bitstream::parse_hdr10_plus_t35(data);
    let _ = bitstream::sei_hdr_metadata_from_ebsp(data);
    let _ = bitstream::sei_dynamic_hdr_metadata_from_ebsp(data);
    let _ = (
        bitstream::sei_may_carry_hdr(data),
        bitstream::sei_may_carry_dynamic_hdr(data),
    );
    let _ = bitstream::rbsp_from_ebsp_with_positions(data);
    for size in 1..=4 {
        let _ = bitstream::split_avcc_nals(data, size);
    }
    for codec in [bitstream::NalCodec::H264, bitstream::NalCodec::Hevc] {
        let mut gate = bitstream::PreRollGate::new(codec);
        let mut au = bitstream::AuScan::default();
        for nal in bitstream::split_annexb_nals(data) {
            gate.scan(&mut au, nal);
        }
        let _ = au.disposable();
    }
}

/// Everything a player does with a loaded subtitle timeline.
fn exercise_subtitles(engine: &mut SubtitleEngine) {
    for t in [-1.0, 0.0, 0.5, 1.0, 3.0, 10.5, 21.0, 1e9, f64::NAN] {
        let _ = engine.active_all_at(t);
        let _ = engine.active_bitmap_arc_at(t);
        let _ = engine.next_change_after(t);
        engine.trim_bitmap_cache(t);
    }
    engine.set_forced_only(true);
    let _ = engine.active_bitmap_at(10.5);
}

/// Text subtitles: the first byte picks the extension.
pub fn subs_text(data: &[u8]) {
    let Some((&pick, body)) = data.split_first() else {
        return;
    };
    let ext = [
        Some("srt"),
        Some("vtt"),
        Some("ass"),
        Some("ssa"),
        Some("ttml"),
        None,
    ][usize::from(pick) % 6];
    let _ = subs::decode_text(body);
    if let Ok(mut engine) = SubtitleEngine::from_file_bytes(body.to_vec(), ext) {
        exercise_subtitles(&mut engine);
    }
}

/// Bitmap subtitles: `.sup`, or `.idx` + `.sub` split at the first NUL.
pub fn subs_bitmap(data: &[u8]) {
    if let Ok(mut engine) = SubtitleEngine::from_file_bytes(data.to_vec(), Some("sup")) {
        exercise_subtitles(&mut engine);
    }
    let split = data.iter().position(|&b| b == 0).unwrap_or(0);
    let (idx, sub) = data.split_at(split);
    let idx = String::from_utf8_lossy(idx);
    if let Ok(mut engine) = SubtitleEngine::from_vobsub(&idx, sub.to_vec()) {
        exercise_subtitles(&mut engine);
    }
}

/// Streamed packets: the first byte picks the codec, the rest is one
/// packet; the second form splits a track header off at the first NUL.
pub fn subs_packets(data: &[u8]) {
    let Some((&pick, body)) = data.split_first() else {
        return;
    };
    let codec = match pick % 6 {
        0 => SubtitleCodec::Srt,
        1 => SubtitleCodec::WebVtt,
        2 => SubtitleCodec::Ass,
        3 => SubtitleCodec::Tx3g,
        4 => SubtitleCodec::Pgs,
        _ => SubtitleCodec::VobSub,
    };
    let split = body.iter().position(|&b| b == 0).unwrap_or(0);
    let (header, payload) = body.split_at(split);
    let mut engine = SubtitleEngine::new();
    engine.set_track_header(&codec, header);
    let packet = Packet {
        track_id: 1,
        kind: TrackKind::Subtitle,
        pts_secs: 1.0,
        dts_secs: 1.0,
        duration_secs: 2.0,
        is_keyframe: true,
        data: payload.to_vec(),
    };
    engine.push_packet(&codec, &packet);
    exercise_subtitles(&mut engine);
}
