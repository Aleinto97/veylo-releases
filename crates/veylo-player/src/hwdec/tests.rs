//! Live VA-API tests: encode short clips with `ffmpeg`, decode them on the
//! render node and compare every frame with FFmpeg's software decode.
//! They skip (with a message) when ffmpeg, libva or a render node is
//! missing, unless `VEYLO_REQUIRE_VAAPI=1` is set.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::bitstream::{self, AvccConfig, NalHeader};
use crate::{Packet, PixelFormat, TrackKind, VideoFrame, ZeroCopyFrame};

fn require() -> bool {
    std::env::var("VEYLO_REQUIRE_VAAPI").is_ok_and(|v| v == "1")
}

fn skip(why: &str) {
    assert!(!require(), "VA-API test required but unavailable: {why}");
    eprintln!("skipping VA-API test: {why}");
}

fn have_ffmpeg() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

struct TempFiles(Vec<PathBuf>);

impl Drop for TempFiles {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

static COUNTER: AtomicU32 = AtomicU32::new(0);

fn temp_path(ext: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("veylo-hwdec-{}-{n}.{ext}", std::process::id()))
}

fn run(cmd: &mut Command) {
    let out = cmd.output().expect("run ffmpeg");
    assert!(
        out.status.success(),
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Encode `secs` of testsrc2 at `w`x`h` with libx264 and the given options;
/// returns the Annex B stream and FFmpeg's software-decoded NV12 frames.
fn make_clip(
    w: u32,
    h: u32,
    secs: f32,
    x264: &[&str],
    files: &mut TempFiles,
) -> (Vec<u8>, Vec<Vec<u8>>) {
    let es = temp_path("h264");
    let raw = temp_path("nv12");
    files.0.push(es.clone());
    files.0.push(raw.clone());
    let mut enc = Command::new("ffmpeg");
    enc.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
    ])
    .arg(format!("testsrc2=size={w}x{h}:rate=30"))
    .args([
        "-t",
        &secs.to_string(),
        "-pix_fmt",
        "yuv420p",
        "-c:v",
        "libx264",
    ])
    .args(x264)
    .args(["-f", "h264"])
    .arg(&es);
    run(&mut enc);
    let mut dec = Command::new("ffmpeg");
    dec.args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(&es)
        .args([
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "nv12",
            "-f",
            "rawvideo",
        ])
        .arg(&raw);
    run(&mut dec);
    let stream = std::fs::read(&es).unwrap();
    let frame_size = (w * h + 2 * w.div_ceil(2) * h.div_ceil(2)) as usize;
    let frames = std::fs::read(&raw)
        .unwrap()
        .chunks(frame_size)
        .map(|c| c.to_vec())
        .collect();
    (stream, frames)
}

/// Group Annex B NAL units into access units (each starts at an AUD or,
/// lacking AUDs, at a parameter set / slice with first_mb_in_slice == 0).
fn access_units(stream: &[u8]) -> Vec<Vec<&[u8]>> {
    let mut aus: Vec<Vec<&[u8]>> = Vec::new();
    let mut seen_slice = false;
    for nal in bitstream::split_annexb_nals(stream) {
        let ty = NalHeader::parse(nal).unwrap().nal_unit_type;
        let first_mb_zero = matches!(ty, 1 | 5) && nal.get(1).is_some_and(|b| b & 0x80 != 0);
        let starts =
            aus.is_empty() || ty == 9 || (seen_slice && (matches!(ty, 7 | 8) || first_mb_zero));
        if starts && !(ty != 9 && aus.last().is_some_and(|a| !a.is_empty() && !seen_slice)) {
            aus.push(Vec::new());
            seen_slice = false;
        }
        if matches!(ty, 1 | 5) {
            seen_slice = true;
        }
        aus.last_mut().unwrap().push(nal);
    }
    aus
}

fn packet(data: Vec<u8>, index: usize, keyframe: bool) -> Packet {
    Packet {
        track_id: 1,
        kind: TrackKind::Video,
        pts_secs: index as f64 / 30.0,
        dts_secs: index as f64 / 30.0,
        duration_secs: 1.0 / 30.0,
        is_keyframe: keyframe,
        data,
    }
}

fn is_idr(au: &[&[u8]]) -> bool {
    au.iter().any(|n| n[0] & 0x1f == 5)
}

fn track(w: u32, h: u32, extra_data: Vec<u8>, nal_length_size: u8) -> VideoTrackInfo {
    VideoTrackInfo {
        track_id: 1,
        codec: VideoCodec::H264,
        width: w,
        height: h,
        fps: 30.0,
        timescale: 30,
        duration_secs: 1.0,
        extra_data,
        nal_length_size,
        color_space: None,
        color_range: None,
        transfer: None,
        hdr_metadata: crate::HdrMetadata::default(),
        sar: (1, 1),
        rotation_deg: 0,
        dolby_vision_profile: None,
        dolby_vision_base: None,
    }
}

fn open_decoder(t: &VideoTrackInfo) -> Option<Box<dyn VideoDecoder>> {
    match create_video_decoder(t) {
        Ok(d) => Some(d),
        Err(e) => {
            skip(&format!("cannot create decoder: {e}"));
            None
        }
    }
}

fn nv12_bytes(f: &VideoFrame) -> Vec<u8> {
    let mut v = Vec::with_capacity(f.y_plane.len() + f.uv_plane.len());
    for row in f.y_plane.chunks(f.y_stride as usize) {
        v.extend_from_slice(&row[..f.width as usize]);
    }
    let uv_w = f.width.div_ceil(2) as usize * 2;
    for row in f.uv_plane.chunks(f.uv_stride as usize) {
        v.extend_from_slice(&row[..uv_w]);
    }
    v
}

fn assert_frames_match(label: &str, got: &[VideoFrame], want: &[Vec<u8>], w: u32, h: u32) {
    assert_eq!(got.len(), want.len(), "{label}: frame count");
    for (i, (f, reference)) in got.iter().zip(want).enumerate() {
        assert_eq!(
            (f.width, f.height, f.format),
            (w, h, PixelFormat::Nv12),
            "{label}: frame {i} geometry"
        );
        let bytes = nv12_bytes(f);
        if &bytes != reference {
            let diff = bytes
                .iter()
                .zip(reference.iter())
                .filter(|(a, b)| a != b)
                .count();
            panic!(
                "{label}: frame {i} (pts {:.3}) differs from software decode in {diff} bytes",
                f.pts_secs
            );
        }
    }
    // The test pattern is colourful: luma and chroma must carry real data.
    let f = &got[got.len() / 2];
    assert!(
        f.y_plane.iter().any(|&v| v > 16) && f.y_plane.iter().any(|&v| v != f.y_plane[0]),
        "{label}: flat luma"
    );
    assert!(
        f.uv_plane.iter().any(|&v| v != 128),
        "{label}: neutral chroma"
    );
}

fn decode_all(dec: &mut dyn VideoDecoder, packets: &[Packet]) -> Vec<VideoFrame> {
    let mut frames = Vec::new();
    for p in packets {
        frames.extend(dec.decode(p).expect("decode"));
    }
    frames.extend(dec.flush().expect("flush"));
    frames
}

fn ready() -> bool {
    if !have_ffmpeg() {
        skip("ffmpeg not found");
        return false;
    }
    match probe_vaapi() {
        Ok(info) if info.profiles.iter().any(|p| p.starts_with("VAProfileH264")) => true,
        Ok(info) => {
            skip(&format!("{} has no H.264 profiles", info.device_path));
            false
        }
        Err(e) => {
            skip(&format!("{e}"));
            false
        }
    }
}

#[test]
fn probe_lists_driver_and_profiles() {
    match probe_vaapi() {
        Ok(info) => {
            eprintln!(
                "VA-API {}.{} on {}: {} [{}]",
                info.major_version,
                info.minor_version,
                info.device_path,
                info.vendor,
                info.profiles.join(", ")
            );
            assert!(info.device_path.starts_with("/dev/dri/renderD"));
            assert!(info.major_version >= 1);
            assert!(!info.profiles.is_empty());
        }
        Err(e) => skip(&format!("{e}")),
    }
}

#[test]
fn every_open_shares_one_initialised_display() {
    let first = match vaapi::Display::open() {
        Ok(d) => d,
        Err(e) => return skip(&format!("{e}")),
    };
    let second = vaapi::Display::open().expect("the shared display opens again");
    assert_eq!(first.dpy, second.dpy, "one vaInitialize per process");
    drop(first);
    // Dropping one handle leaves the display usable for the others.
    assert!(!second.profiles().expect("profiles").is_empty());
    let third = vaapi::Display::open().expect("still shared");
    assert_eq!(third.dpy, second.dpy);
}

/// Decode Annex B access units and compare with software output.
fn check_annexb(label: &str, w: u32, h: u32, x264: &[&str]) {
    if !ready() {
        return;
    }
    let mut files = TempFiles(Vec::new());
    let (stream, want) = make_clip(w, h, 1.0, x264, &mut files);
    let aus = access_units(&stream);
    let packets: Vec<Packet> = aus
        .iter()
        .enumerate()
        .map(|(i, au)| packet(bitstream::avcc_to_annexb_from(au), i, is_idr(au)))
        .collect();
    let Some(mut dec) = open_decoder(&track(w, h, Vec::new(), 0)) else {
        return;
    };
    eprintln!("{label}: {} access units via {}", packets.len(), dec.name());
    let got = decode_all(dec.as_mut(), &packets);
    assert_frames_match(label, &got, &want, w, h);
}

#[test]
fn decodes_high_profile_b_frames_annexb() {
    check_annexb(
        "high-bframes",
        320,
        240,
        &[
            "-profile:v",
            "high",
            "-bf",
            "3",
            "-x264-params",
            "aud=1:b-pyramid=normal:ref=4:weightb=1",
        ],
    );
}

#[test]
fn decodes_main_profile_weighted_p_multislice_cropped() {
    // 330x250 -> coded 336x256 with frame cropping; four slices per picture.
    check_annexb(
        "main-slices-crop",
        330,
        250,
        &[
            "-profile:v",
            "main",
            "-bf",
            "2",
            "-x264-params",
            "aud=1:slices=4:weightp=2",
        ],
    );
}

#[test]
fn decodes_constrained_baseline_cavlc() {
    check_annexb(
        "baseline",
        320,
        240,
        &["-profile:v", "baseline", "-x264-params", "aud=1:ref=3"],
    );
}

#[test]
fn decodes_high_profile_with_scaling_matrices() {
    check_annexb(
        "high-cqm",
        320,
        240,
        &[
            "-profile:v",
            "high",
            "-bf",
            "2",
            "-x264-params",
            "aud=1:cqm=jvt",
        ],
    );
}

/// AVCC (MP4-style) packets with an `avcC` record, plus reset/seek handling.
#[test]
fn decodes_avcc_and_recovers_after_reset() {
    if !ready() {
        return;
    }
    let (w, h) = (320, 240);
    let mut files = TempFiles(Vec::new());
    let (stream, want) = make_clip(
        w,
        h,
        1.0,
        &[
            "-profile:v",
            "high",
            "-bf",
            "2",
            "-g",
            "10",
            "-x264-params",
            "aud=1",
        ],
        &mut files,
    );
    let aus = access_units(&stream);
    let mut cfg = AvccConfig {
        configuration_version: 1,
        nal_length_size: 4,
        ..Default::default()
    };
    for au in &aus {
        for nal in au {
            match nal[0] & 0x1f {
                7 if cfg.sps.is_empty() => {
                    cfg.profile_indication = nal[1];
                    cfg.profile_compatibility = nal[2];
                    cfg.level_indication = nal[3];
                    cfg.sps.push(nal.to_vec());
                }
                8 if cfg.pps.is_empty() => cfg.pps.push(nal.to_vec()),
                _ => {}
            }
        }
    }
    // MP4 samples carry only VCL / SEI NAL units, 4-byte length prefixed.
    let packets: Vec<Packet> = aus
        .iter()
        .enumerate()
        .map(|(i, au)| {
            let mut data = Vec::new();
            for nal in au.iter().filter(|n| !matches!(n[0] & 0x1f, 7..=9)) {
                data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                data.extend_from_slice(nal);
            }
            packet(data, i, is_idr(au))
        })
        .collect();
    let t = track(w, h, cfg.to_bytes(), 4);
    let Some(mut dec) = open_decoder(&t) else {
        return;
    };
    let got = decode_all(dec.as_mut(), &packets);
    assert_frames_match("avcc", &got, &want, w, h);

    // Seek: decode part of the stream, reset, resume at the IDR of frame 20.
    let Some(mut dec) = open_decoder(&t) else {
        return;
    };
    let idrs: Vec<usize> = aus
        .iter()
        .enumerate()
        .filter(|(_, au)| is_idr(au))
        .map(|(i, _)| i)
        .collect();
    assert!(
        idrs.len() >= 3,
        "expected an IDR every 10 frames, got {idrs:?}"
    );
    for p in &packets[..idrs[1] + 3] {
        dec.decode(p).unwrap();
    }
    dec.reset().unwrap();
    // Packets before the keyframe after a reset are ignored.
    assert!(dec.decode(&packets[idrs[2] - 1]).unwrap().is_empty());
    let got = decode_all(dec.as_mut(), &packets[idrs[2]..]);
    // Display order of frames from the IDR onwards equals the source frames.
    assert_frames_match("avcc-after-reset", &got, &want[idrs[2]..], w, h);
}

#[test]
fn decodes_custom_scaling_matrices() {
    // Asymmetric lists so a raster/zig-zag mix-up cannot go unnoticed.
    let l4: Vec<String> = (0..16).map(|i| (8 + i * 3).to_string()).collect();
    let l8: Vec<String> = (0..64).map(|i| (6 + (i * 7) % 50).to_string()).collect();
    let params = format!(
        "aud=1:cqm4i={l4}:cqm4p={l4r}:cqm8i={l8}:cqm8p={l8}",
        l4 = l4.join(","),
        l4r = l4.iter().rev().cloned().collect::<Vec<_>>().join(","),
        l8 = l8.join(",")
    );
    check_annexb(
        "high-custom-cqm",
        320,
        240,
        &["-profile:v", "high", "-bf", "2", "-x264-params", &params],
    );
}

/// Seek to a non-IDR (open GOP) I picture: leading B pictures that refer to
/// the previous GOP are dropped and the rest matches the software decode.
#[test]
fn recovers_at_open_gop_i_frame() {
    if !ready() {
        return;
    }
    let (w, h) = (320, 240);
    let mut files = TempFiles(Vec::new());
    let (stream, want) = make_clip(
        w,
        h,
        1.0,
        &[
            "-profile:v",
            "high",
            "-bf",
            "3",
            "-g",
            "12",
            "-x264-params",
            "aud=1:open-gop=1:scenecut=0",
        ],
        &mut files,
    );
    let aus = access_units(&stream);
    // First I slice (slice_type 2 or 7) that is not an IDR, after frame 0.
    let is_non_idr_i = |au: &Vec<&[u8]>| {
        au.iter().any(|n| {
            n[0] & 0x1f == 1 && {
                let rbsp = bitstream::rbsp_from_ebsp(&n[1..]);
                let mut r = bitstream::BitReader::new(&rbsp);
                r.read_ue().unwrap();
                r.read_ue().unwrap() % 5 == 2
            }
        })
    };
    let Some(start) = aus.iter().skip(1).position(is_non_idr_i).map(|i| i + 1) else {
        skip("encoder produced no open-GOP I frame");
        return;
    };
    let packets: Vec<Packet> = aus
        .iter()
        .enumerate()
        .map(|(i, au)| packet(bitstream::avcc_to_annexb_from(au), i, is_idr(au)))
        .collect();
    let Some(mut dec) = open_decoder(&track(w, h, Vec::new(), 0)) else {
        return;
    };
    for p in &packets[..start - 2] {
        dec.decode(p).unwrap();
    }
    dec.reset().unwrap();
    // Re-send the parameter sets the way a demuxer seek would (Annex B: in-band).
    let mut ps = Vec::new();
    for nal in aus[0].iter().filter(|n| matches!(n[0] & 0x1f, 7 | 8)) {
        ps.extend_from_slice(&[0, 0, 0, 1]);
        ps.extend_from_slice(nal);
    }
    dec.decode(&packet(ps, 0, false)).unwrap();
    let got = decode_all(dec.as_mut(), &packets[start..]);
    assert!(!got.is_empty());
    let first = want
        .iter()
        .position(|f| *f == nv12_bytes(&got[0]))
        .expect("first frame after seek not in source");
    assert!(
        first > 0,
        "the recovery I frame cannot be the first source frame"
    );
    assert_eq!(
        first + got.len(),
        want.len(),
        "frames after the recovery point are contiguous to the end"
    );
    assert_frames_match("open-gop-seek", &got, &want[first..], w, h);
}

/// A stream without whole intra pictures but the first: a column of intra
/// blocks moves over the P pictures, and an SEI recovery point says from
/// where on they are right. A start there shows them from then on, and
/// nothing before.
#[test]
fn starts_where_a_stream_refreshes_itself() {
    if !ready() {
        return;
    }
    for bframes in [0, 2] {
        let (w, h) = (320, 240);
        let mut files = TempFiles(Vec::new());
        let x264 = format!("aud=1:intra-refresh=1:keyint=30:min-keyint=30:bframes={bframes}");
        let args = ["-profile:v", "high", "-x264-params", &x264];
        let (stream, want) = make_clip(w, h, 3.0, &args, &mut files);
        let aus = access_units(&stream);
        let recovers = |au: &Vec<&[u8]>| {
            let sei = au.iter().filter(|n| n[0] & 0x1f == 6);
            sei.filter_map(|n| bitstream::h264::recovery_frame_cnt(&n[1..]))
                .next()
        };
        let found = aus
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(i, au)| Some((i, recovers(au)?)));
        let Some((start, count)) = found.filter(|_| aus.iter().skip(1).all(|au| !is_idr(au)))
        else {
            skip("encoder does not refresh bit by bit");
            return;
        };
        let packets: Vec<Packet> = aus
            .iter()
            .enumerate()
            .map(|(i, au)| {
                packet(
                    bitstream::avcc_to_annexb_from(au),
                    i,
                    recovers(au).is_some(),
                )
            })
            .collect();
        let Some(mut dec) = open_decoder(&track(w, h, Vec::new(), 0)) else {
            return;
        };
        dec.decode(&packets[0]).unwrap();
        dec.reset().unwrap();
        let mut got = dec.decode(&packets[start]).unwrap();
        assert!(got.is_empty() && dec.refreshing());
        for p in &packets[start + 1..] {
            got.extend(dec.decode(p).unwrap());
        }
        assert!(!dec.refreshing());
        got.extend(dec.flush().unwrap());
        let first = want.iter().position(|f| *f == nv12_bytes(&got[0]));
        let first = first.expect("the first picture shown is one of the film's");
        assert!(
            first >= start + count as usize,
            "{first} from {start} on, {count} later"
        );
        // (The count is of reference pictures: up to so many others are between two.)
        let most = count as usize * (1 + bframes) + 3;
        assert!(
            first <= start + most,
            "{first} from {start} on, {count} later"
        );
        assert_eq!(first + got.len(), want.len());
        assert_frames_match("refresh", &got, &want[first..], w, h);
    }
}

/// A channel goes from one sequence to another of the same size: the pictures
/// still held back for their turn keep the colours they were made with.
#[test]
fn pictures_keep_their_colours_across_a_new_sequence() {
    let (w, h) = (320, 240);
    let of = |matrix: &str, transfer: &str| format!("colormatrix={matrix}:transfer={transfer}");
    let halves = [of("bt709", "bt709"), of("bt2020nc", "smpte2084")];
    let check = |label: &str, first: usize, got: Vec<VideoFrame>| {
        assert!(
            first > 4 && got.len() > first + 4,
            "{label}: {first} of {}",
            got.len()
        );
        for (i, frame) in got.iter().enumerate() {
            let want = if i < first {
                (ColorSpace::Bt709, TransferFunction::Sdr)
            } else {
                (ColorSpace::Bt2020, TransferFunction::Pq)
            };
            assert_eq!(
                (frame.color_space, frame.transfer),
                want,
                "{label}: picture {i}"
            );
        }
    };
    if ready() {
        let mut files = TempFiles(Vec::new());
        let clips = halves.each_ref().map(|colors| {
            let x264 = format!("aud=1:bframes=3:b-pyramid=none:scenecut=0:{colors}");
            make_clip(
                w,
                h,
                0.4,
                &["-profile:v", "high", "-x264-params", &x264],
                &mut files,
            )
        });
        let aus: Vec<_> = clips
            .iter()
            .map(|(stream, _)| access_units(stream))
            .collect();
        let packets: Vec<Packet> = aus
            .iter()
            .flatten()
            .enumerate()
            .map(|(i, au)| packet(bitstream::avcc_to_annexb_from(au), i, is_idr(au)))
            .collect();
        if let Some(mut dec) = open_decoder(&track(w, h, Vec::new(), 0)) {
            check("h264", clips[0].1.len(), decode_all(dec.as_mut(), &packets));
        }
    }
    if hevc_ready() {
        let mut files = TempFiles(Vec::new());
        let clips = halves.each_ref().map(|colors| {
            let x265 = format!("bframes=3:keyint=60:scenecut=0:repeat-headers=1:{colors}");
            make_hevc_clip(w, h, 0.4, false, &x265, None, &mut files)
        });
        let aus: Vec<_> = clips
            .iter()
            .flat_map(|(stream, _)| hevc_access_units(stream))
            .collect();
        if let Some(mut dec) = open_decoder(&hevc_track(w, h, Vec::new(), 0)) {
            let got = decode_all(dec.as_mut(), &annexb_packets(&aus));
            check("hevc", clips[0].1.len(), got);
        }
    }
}

/// Both readback paths (vaDeriveImage and vaCreateImage + vaGetImage)
/// produce identical, correct frames.
#[test]
fn get_image_fallback_matches_derive() {
    if !ready() {
        return;
    }
    let (w, h) = (330, 250);
    let mut files = TempFiles(Vec::new());
    let (stream, want) = make_clip(
        w,
        h,
        0.5,
        &["-profile:v", "high", "-bf", "2", "-x264-params", "aud=1"],
        &mut files,
    );
    let aus = access_units(&stream);
    let packets: Vec<Packet> = aus
        .iter()
        .enumerate()
        .map(|(i, au)| packet(bitstream::avcc_to_annexb_from(au), i, is_idr(au)))
        .collect();
    let t = track(w, h, Vec::new(), 0);
    let mut derive = VaapiH264Decoder::new(&t).expect("decoder");
    let got = decode_all(&mut derive, &packets);
    eprintln!(
        "default readback uses vaDeriveImage: {}",
        derive.uses_derive_image()
    );
    assert_frames_match("readback-default", &got, &want, w, h);
    let mut copy = VaapiH264Decoder::new(&t).expect("decoder");
    copy.force_get_image();
    let got = decode_all(&mut copy, &packets);
    assert!(!copy.uses_derive_image());
    assert_frames_match("readback-getimage", &got, &want, w, h);
}

// ---------------------------------------------------------------------------
// HEVC / H.265 (Main and Main10) and DMA-BUF export.

use crate::bitstream::hevc::{
    self as hevc, HevcNalHeader, HvccConfig, ParsedNal as HevcNal, Pps as HevcPps,
    SliceSegmentHeader, Sps as HevcSps,
};
use crate::{ColorSpace, TransferFunction};

/// What a test stream actually uses, from this crate's own parser.
#[derive(Debug, Default)]
struct HevcFeatures {
    max_slices_per_picture: usize,
    b_slices: usize,
    weighted_slices: usize,
    entry_points: usize,
    sps_scaling_list_data: bool,
    scaling_list_enabled: bool,
    rasl: usize,
    cra: usize,
}

fn hevc_features(stream: &[u8]) -> HevcFeatures {
    let mut f = HevcFeatures::default();
    let (mut sps, mut pps) = (None, None);
    let mut slices_in_pic = 0;
    for raw in bitstream::split_annexb_nals(stream) {
        let nal = HevcNal::new(raw).unwrap();
        let t = nal.header.nal_unit_type;
        match t {
            33 => {
                let s = HevcSps::parse(&nal.rbsp).unwrap();
                f.sps_scaling_list_data |= s.sps_scaling_list_data_present_flag;
                f.scaling_list_enabled |= s.scaling_list_enabled_flag;
                sps = Some(s);
            }
            34 => pps = Some(HevcPps::parse(&nal.rbsp, sps.as_ref().unwrap()).unwrap()),
            t if hevc::is_slice(t) => {
                let sh = SliceSegmentHeader::parse(
                    &nal.rbsp,
                    &nal.header,
                    sps.as_ref().unwrap(),
                    pps.as_ref().unwrap(),
                    None,
                )
                .unwrap();
                slices_in_pic = if sh.first_slice_segment_in_pic_flag {
                    1
                } else {
                    slices_in_pic + 1
                };
                f.max_slices_per_picture = f.max_slices_per_picture.max(slices_in_pic);
                f.b_slices += sh.slice_type.is_b() as usize;
                f.weighted_slices += sh.pred_weight_table.is_some() as usize;
                f.entry_points += sh.num_entry_point_offsets as usize;
                f.rasl += hevc::is_rasl(t) as usize;
                f.cra += hevc::is_cra(t) as usize;
            }
            _ => {}
        }
    }
    f
}

fn hevc_ready() -> bool {
    if !have_ffmpeg() {
        skip("ffmpeg not found");
        return false;
    }
    match probe_vaapi() {
        Ok(info) if info.profiles.iter().any(|p| p == "VAProfileHEVCMain") => true,
        Ok(info) => {
            skip(&format!("{} has no HEVC Main profile", info.device_path));
            false
        }
        Err(e) => {
            skip(&format!("{e}"));
            false
        }
    }
}

/// True when this ffmpeg's libx265 can encode 10-bit 4:2:0.
fn libx265_10bit() -> bool {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-h", "encoder=libx265"])
        .output()
        .is_ok_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|l| l.contains("Supported pixel formats") && l.contains("yuv420p10le"))
        })
}

/// Encode `secs` of testsrc2 with libx265 (`x265` params appended to
/// `aud=1`); returns the Annex B stream and FFmpeg's software-decoded NV12
/// (8-bit) or P010 (10-bit) frames.
fn make_hevc_clip(
    w: u32,
    h: u32,
    secs: f32,
    ten_bit: bool,
    x265: &str,
    vf: Option<&str>,
    files: &mut TempFiles,
) -> (Vec<u8>, Vec<Vec<u8>>) {
    let es = temp_path("hevc");
    let raw = temp_path("yuv");
    files.0.push(es.clone());
    files.0.push(raw.clone());
    let mut enc = Command::new("ffmpeg");
    enc.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
    ])
    .arg(format!("testsrc2=size={w}x{h}:rate=30"));
    if let Some(vf) = vf {
        enc.args(["-vf", vf]);
    }
    enc.args([
        "-t",
        &secs.to_string(),
        "-pix_fmt",
        if ten_bit { "yuv420p10le" } else { "yuv420p" },
        "-c:v",
        "libx265",
        "-x265-params",
        &format!("log-level=error:aud=1:{x265}"),
        "-f",
        "hevc",
    ])
    .arg(&es);
    run(&mut enc);
    let mut dec = Command::new("ffmpeg");
    dec.args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(&es)
        .args([
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            if ten_bit { "p010le" } else { "nv12" },
            "-f",
            "rawvideo",
        ])
        .arg(&raw);
    run(&mut dec);
    let stream = std::fs::read(&es).unwrap();
    let bps = if ten_bit { 2 } else { 1 };
    let frame_size = bps * (w * h + 2 * w.div_ceil(2) * h.div_ceil(2)) as usize;
    let frames = std::fs::read(&raw)
        .unwrap()
        .chunks(frame_size)
        .map(|c| c.to_vec())
        .collect();
    (stream, frames)
}

fn hevc_type(nal: &[u8]) -> u8 {
    HevcNalHeader::parse(nal).unwrap().nal_unit_type
}

/// Group Annex B NAL units into access units at each AUD.
fn hevc_access_units(stream: &[u8]) -> Vec<Vec<&[u8]>> {
    let mut aus: Vec<Vec<&[u8]>> = Vec::new();
    for nal in bitstream::split_annexb_nals(stream) {
        if aus.is_empty() || hevc_type(nal) == 35 {
            aus.push(Vec::new());
        }
        aus.last_mut().unwrap().push(nal);
    }
    aus
}

fn hevc_is_irap(au: &[&[u8]]) -> bool {
    au.iter().any(|n| (16..=23).contains(&hevc_type(n)))
}

fn hevc_is_idr(au: &[&[u8]]) -> bool {
    au.iter().any(|n| matches!(hevc_type(n), 19 | 20))
}

fn hevc_track(w: u32, h: u32, extra_data: Vec<u8>, nal_length_size: u8) -> VideoTrackInfo {
    VideoTrackInfo {
        codec: VideoCodec::Hevc,
        ..track(w, h, extra_data, nal_length_size)
    }
}

fn annexb_packets(aus: &[Vec<&[u8]>]) -> Vec<Packet> {
    aus.iter()
        .enumerate()
        .map(|(i, au)| packet(bitstream::avcc_to_annexb_from(au), i, hevc_is_irap(au)))
        .collect()
}

/// Visible bytes of a frame (NV12 or P010) in FFmpeg's rawvideo layout.
fn frame_bytes(f: &VideoFrame) -> Vec<u8> {
    let bps = if f.format == PixelFormat::P010 { 2 } else { 1 };
    let mut v = Vec::with_capacity(f.y_plane.len() + f.uv_plane.len());
    let y_row = f.width as usize * bps;
    for row in f.y_plane.chunks(f.y_stride as usize) {
        v.extend_from_slice(&row[..y_row]);
    }
    let uv_row = f.width.div_ceil(2) as usize * 2 * bps;
    for row in f.uv_plane.chunks(f.uv_stride as usize) {
        v.extend_from_slice(&row[..uv_row]);
    }
    v
}

fn assert_hevc_frames_match(
    label: &str,
    got: &[VideoFrame],
    want: &[Vec<u8>],
    w: u32,
    h: u32,
    format: PixelFormat,
) {
    assert_eq!(got.len(), want.len(), "{label}: frame count");
    for (i, (f, reference)) in got.iter().zip(want).enumerate() {
        assert_eq!(
            (f.width, f.height, f.format),
            (w, h, format),
            "{label}: frame {i} geometry"
        );
        let bytes = frame_bytes(f);
        if &bytes != reference {
            let diff = bytes
                .iter()
                .zip(reference.iter())
                .filter(|(a, b)| a != b)
                .count();
            panic!(
                "{label}: frame {i} (pts {:.3}) differs from software decode in {diff} of {} bytes",
                f.pts_secs,
                bytes.len()
            );
        }
    }
    let f = &got[got.len() / 2];
    assert!(
        f.y_plane.iter().any(|&v| v != f.y_plane[0]),
        "{label}: flat luma"
    );
    assert!(
        f.uv_plane.iter().any(|&v| v != f.uv_plane[0]),
        "{label}: flat chroma"
    );
}

fn check_hevc_annexb(
    label: &str,
    w: u32,
    h: u32,
    x265: &str,
    vf: Option<&str>,
    expect: impl FnOnce(&HevcFeatures),
) {
    if !hevc_ready() {
        return;
    }
    let mut files = TempFiles(Vec::new());
    let (stream, want) = make_hevc_clip(w, h, 1.0, false, x265, vf, &mut files);
    let features = hevc_features(&stream);
    eprintln!("{label}: {features:?}");
    expect(&features);
    let packets = annexb_packets(&hevc_access_units(&stream));
    let Some(mut dec) = open_decoder(&hevc_track(w, h, Vec::new(), 0)) else {
        return;
    };
    eprintln!("{label}: {} access units via {}", packets.len(), dec.name());
    let got = decode_all(dec.as_mut(), &packets);
    assert_hevc_frames_match(label, &got, &want, w, h, PixelFormat::Nv12);
}

#[test]
fn hevc_decodes_main_b_pyramid_annexb() {
    check_hevc_annexb(
        "hevc-main-bframes",
        320,
        240,
        "bframes=4:b-pyramid=1:ref=4:keyint=60:min-keyint=60:scenecut=0",
        None,
        |f| assert!(f.b_slices > 10 && f.entry_points > 0),
    );
}

#[test]
fn hevc_decodes_cropped_multislice_wpp_weighted() {
    // 330x250 -> coded 336x256 with a conformance window; four slices with
    // WPP entry points, weighted P/B prediction triggered by a fade.
    check_hevc_annexb(
        "hevc-slices-crop-weighted",
        330,
        250,
        "bframes=3:slices=4:weightp=1:weightb=1:ref=3",
        Some("fade=in:0:20"),
        |f| assert!(f.max_slices_per_picture == 4 && f.weighted_slices > 0 && f.b_slices > 0),
    );
}

#[test]
fn hevc_decodes_default_scaling_lists_and_lossless_cus() {
    check_hevc_annexb(
        "hevc-scaling-list",
        320,
        240,
        "bframes=2:wpp=0:scaling-list=default:sign-hide=1:rdoq-level=2:tskip=1",
        None,
        |f| assert!(f.scaling_list_enabled && !f.sps_scaling_list_data && f.entry_points == 0),
    );
}

/// Asymmetric custom lists (HM file format, raster order) so that a
/// raster / diagonal / transposed mix-up cannot go unnoticed.
#[test]
fn hevc_decodes_custom_asymmetric_scaling_lists() {
    let path = temp_path("scl");
    let files = TempFiles(vec![path.clone()]);
    let mut text = String::new();
    let names = ["INTRA", "INTER"];
    let comps = ["LUMA", "CHROMAU", "CHROMAV"];
    for (size_id, n) in [(0, 4usize), (1, 8), (2, 16), (3, 32)] {
        let lists: Vec<usize> = if size_id == 3 {
            vec![0, 3]
        } else {
            (0..6).collect()
        };
        for &list in &lists {
            let name = format!("{}{n}X{n}_{}", names[list / 3], comps[list % 3]);
            let side = n.min(8);
            text.push_str(&format!("{name} =\n"));
            for y in 0..side {
                let row: Vec<String> = (0..side)
                    .map(|x| (6 + 3 * x + 7 * y + 2 * list + size_id).to_string())
                    .collect();
                text.push_str(&row.join(","));
                text.push_str(",\n");
            }
            if size_id >= 2 {
                text.push_str(&format!("{name}_DC =\n{},\n", 12 + list + size_id));
            }
        }
    }
    std::fs::write(&path, text).unwrap();
    check_hevc_annexb(
        "hevc-custom-scaling-list",
        320,
        240,
        &format!("bframes=2:scaling-list={}", path.display()),
        None,
        |f| {
            assert!(
                f.sps_scaling_list_data,
                "x265 ignored the scaling list file"
            )
        },
    );
    drop(files);
}

/// `hvcC` MP4 (demuxed with the crate's MP4 reader), then reset / seek to
/// a later IDR picture.
#[test]
fn hevc_decodes_hvcc_mp4_and_recovers_after_reset() {
    if !hevc_ready() {
        return;
    }
    let (w, h) = (320, 240);
    let mut files = TempFiles(Vec::new());
    let (_stream, want) = make_hevc_clip(
        w,
        h,
        1.0,
        false,
        "bframes=3:keyint=10:min-keyint=10:open-gop=0:scenecut=0",
        None,
        &mut files,
    );
    let mp4 = temp_path("mp4");
    files.0.push(mp4.clone());
    let es = files.0[0].clone();
    run(Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-r", "30", "-i"])
        .arg(&es)
        .args(["-c", "copy", "-tag:v", "hvc1"])
        .arg(&mp4));
    let mut demux = crate::demux::open_file(&mp4).expect("open mp4");
    let t = demux.info().video.clone().expect("video track");
    assert_eq!(t.codec, VideoCodec::Hevc);
    let cfg = HvccConfig::parse(&t.extra_data).expect("hvcC");
    assert!(!cfg.sps().is_empty() && !cfg.pps().is_empty());
    let mut packets = Vec::new();
    while let Some(p) = demux.next_packet().unwrap() {
        if p.kind == TrackKind::Video {
            packets.push(p);
        }
    }
    let Some(mut dec) = open_decoder(&t) else {
        return;
    };
    let got = decode_all(dec.as_mut(), &packets);
    assert_hevc_frames_match("hevc-mp4", &got, &want, w, h, PixelFormat::Nv12);

    let keys: Vec<usize> = packets
        .iter()
        .enumerate()
        .filter(|(_, p)| p.is_keyframe)
        .map(|(i, _)| i)
        .collect();
    assert!(
        keys.len() >= 3,
        "expected an IDR every 10 frames, got {keys:?}"
    );
    let Some(mut dec) = open_decoder(&t) else {
        return;
    };
    for p in &packets[..keys[1] + 3] {
        dec.decode(p).unwrap();
    }
    dec.reset().unwrap();
    assert!(dec.decode(&packets[keys[2] - 1]).unwrap().is_empty());
    let got = decode_all(dec.as_mut(), &packets[keys[2]..]);
    assert_hevc_frames_match(
        "hevc-mp4-after-reset",
        &got,
        &want[keys[2]..],
        w,
        h,
        PixelFormat::Nv12,
    );
}

/// Seek to an open-GOP CRA picture: its RASL pictures reference the
/// previous GOP and are dropped; the rest matches the software decode.
#[test]
fn hevc_recovers_at_open_gop_cra() {
    if !hevc_ready() {
        return;
    }
    let (w, h) = (320, 240);
    let mut files = TempFiles(Vec::new());
    let (stream, want) = make_hevc_clip(
        w,
        h,
        1.0,
        false,
        "bframes=3:keyint=12:min-keyint=12:open-gop=1:scenecut=0:radl=0",
        None,
        &mut files,
    );
    let features = hevc_features(&stream);
    assert!(features.cra > 0 && features.rasl > 0, "{features:?}");
    let aus = hevc_access_units(&stream);
    let Some(start) = aus
        .iter()
        .skip(1)
        .position(|au| au.iter().any(|n| hevc_type(n) == 21))
        .map(|i| i + 1)
    else {
        skip("encoder produced no CRA picture");
        return;
    };
    assert!(
        aus.iter()
            .any(|au| au.iter().any(|n| matches!(hevc_type(n), 8 | 9))),
        "open GOP stream without RASL pictures"
    );
    let packets = annexb_packets(&aus);
    let Some(mut dec) = open_decoder(&hevc_track(w, h, Vec::new(), 0)) else {
        return;
    };
    // The full stream decodes RASL pictures normally (CRA mid-sequence).
    let all = decode_all(dec.as_mut(), &packets);
    assert_hevc_frames_match("hevc-open-gop", &all, &want, w, h, PixelFormat::Nv12);

    for p in &packets[..start - 2] {
        dec.decode(p).unwrap();
    }
    dec.reset().unwrap();
    let mut ps = Vec::new();
    for nal in aus[0].iter().filter(|n| matches!(hevc_type(n), 32..=34)) {
        ps.extend_from_slice(&[0, 0, 0, 1]);
        ps.extend_from_slice(nal);
    }
    dec.decode(&packet(ps, 0, false)).unwrap();
    let got = decode_all(dec.as_mut(), &packets[start..]);
    assert!(!got.is_empty());
    let first = want
        .iter()
        .position(|f| *f == frame_bytes(&got[0]))
        .expect("first frame after seek not in source");
    assert!(first > 0, "the CRA cannot be the first source frame");
    assert_eq!(
        first + got.len(),
        want.len(),
        "frames after the CRA are contiguous to the end"
    );
    assert_hevc_frames_match(
        "hevc-open-gop-seek",
        &got,
        &want[first..],
        w,
        h,
        PixelFormat::Nv12,
    );
}

/// One picture in the middle of a long group is lost: only what is made
/// from it is off, and the film goes on.
#[test]
fn hevc_a_lost_picture_does_not_stop_the_film() {
    if !hevc_ready() {
        return;
    }
    let (w, h) = (320, 240);
    let mut files = TempFiles(Vec::new());
    let (stream, want) = make_hevc_clip(
        w,
        h,
        2.0,
        false,
        "bframes=0:keyint=60:min-keyint=60:scenecut=0",
        None,
        &mut files,
    );
    let mut packets = annexb_packets(&hevc_access_units(&stream));
    let Some(mut dec) = open_decoder(&hevc_track(w, h, Vec::new(), 0)) else {
        return;
    };
    packets.remove(5);
    let got = decode_all(dec.as_mut(), &packets);
    assert_eq!(got.len(), want.len() - 1);
    for (i, frame) in got.iter().take(5).enumerate() {
        assert!(
            frame_bytes(frame) == want[i],
            "picture {i} came before the loss"
        );
    }
    let after = &frame_bytes(&got[5]);
    assert!(after != &want[6], "it was made from another picture");
}

/// 8-bit stream signalling BT.2020 / HLG: the VUI reaches the frames.
/// Also checks both readback paths and the hvcC record built from the
/// Annex B parameter sets with length-prefixed packets.
#[test]
fn hevc_readback_paths_and_vui_colour() {
    if !hevc_ready() {
        return;
    }
    let (w, h) = (330, 250);
    let mut files = TempFiles(Vec::new());
    let (stream, want) = make_hevc_clip(
        w,
        h,
        0.5,
        false,
        "bframes=2:colorprim=bt2020:transfer=arib-std-b67:colormatrix=bt2020nc:range=limited:sar=5",
        None,
        &mut files,
    );
    let aus = hevc_access_units(&stream);
    let ps: Vec<&[u8]> = aus[0]
        .iter()
        .copied()
        .filter(|n| matches!(hevc_type(n), 32..=34))
        .collect();
    let cfg = HvccConfig::from_parameter_sets(4, &ps);
    let packets: Vec<Packet> = aus
        .iter()
        .enumerate()
        .map(|(i, au)| {
            let mut data = Vec::new();
            for nal in au.iter().filter(|n| !matches!(hevc_type(n), 32..=35)) {
                data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                data.extend_from_slice(nal);
            }
            packet(data, i, hevc_is_idr(au))
        })
        .collect();
    let mut t = hevc_track(w, h, cfg.to_bytes(), 4);
    // Container values the VUI overrides (SAR, range) or lacks (rotation).
    t.sar = (1, 1);
    t.color_range = Some(crate::ColorRange::Full);
    t.rotation_deg = 180;
    let mut derive = VaapiHevcDecoder::new(&t).expect("decoder");
    let got = decode_all(&mut derive, &packets);
    eprintln!(
        "HEVC default readback uses vaDeriveImage: {}",
        derive.uses_derive_image()
    );
    assert_eq!(
        derive.active_profile().as_deref(),
        Some("VAProfileHEVCMain")
    );
    assert_eq!(derive.output_format(), Some(PixelFormat::Nv12));
    assert_hevc_frames_match(
        "hevc-readback-default",
        &got,
        &want,
        w,
        h,
        PixelFormat::Nv12,
    );
    assert!(got
        .iter()
        .all(|f| f.color_space == ColorSpace::Bt2020 && f.transfer == TransferFunction::Hlg));
    assert!(got.iter().all(|f| f.sar == (40, 33)
        && f.color_range == crate::ColorRange::Limited
        && f.rotation_deg == 180));
    let mut copy = VaapiHevcDecoder::new(&t).expect("decoder");
    copy.force_get_image();
    let got = decode_all(&mut copy, &packets);
    assert!(!copy.uses_derive_image());
    assert_hevc_frames_match(
        "hevc-readback-getimage",
        &got,
        &want,
        w,
        h,
        PixelFormat::Nv12,
    );
}

/// Main10 HDR10 (BT.2020 / PQ) decodes to P010 identical to FFmpeg's
/// software decode. Needs a 10-bit libx265; hosts with an 8-bit-only build
/// skip unless `VEYLO_REQUIRE_HEVC10=1`.
#[test]
fn hevc_main10_hdr10_decodes_to_p010() {
    if !hevc_ready() {
        return;
    }
    if !libx265_10bit() {
        assert!(
            !std::env::var("VEYLO_REQUIRE_HEVC10").is_ok_and(|v| v == "1"),
            "this ffmpeg's libx265 cannot encode yuv420p10le"
        );
        eprintln!("skipping Main10 test: this ffmpeg's libx265 is 8-bit only");
        return;
    }
    match probe_vaapi() {
        Ok(info) if info.profiles.iter().any(|p| p == "VAProfileHEVCMain10") => {}
        _ => {
            skip("no VAProfileHEVCMain10");
            return;
        }
    }
    let (w, h) = (330, 250);
    let mut files = TempFiles(Vec::new());
    let (stream, want) = make_hevc_clip(
        w,
        h,
        1.0,
        true,
        "bframes=3:b-pyramid=1:keyint=15:min-keyint=15:open-gop=1:scenecut=0:\
         colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:hdr10=1:\
         master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):\
         max-cll=1000,400",
        None,
        &mut files,
    );
    let aus = hevc_access_units(&stream);
    let packets = annexb_packets(&aus);
    let t = hevc_track(w, h, Vec::new(), 0);
    let mut dec = VaapiHevcDecoder::new(&t).expect("decoder");
    let got = decode_all(&mut dec, &packets);
    assert_eq!(dec.active_profile().as_deref(), Some("VAProfileHEVCMain10"));
    assert_hevc_frames_match("hevc-main10", &got, &want, w, h, PixelFormat::P010);
    for f in &got {
        assert_eq!(
            (f.color_space, f.transfer),
            (ColorSpace::Bt2020, TransferFunction::Pq)
        );
        // master-display L(10000000,1) and max-cll=1000,400 from the SEI.
        assert_eq!(f.hdr_metadata.max_cll, Some(1000));
        assert_eq!(f.hdr_metadata.max_fall, Some(400));
        assert_eq!(f.hdr_metadata.mastering_max_luminance, Some(1000.0));
        assert_eq!(f.hdr_metadata.mastering_min_luminance, Some(0.0001));
        assert_eq!(f.color_range, crate::ColorRange::Limited);
        assert_eq!(f.y_stride, w * 2);
        // P010 keeps the 10-bit value in the upper bits of each LE sample.
        assert!(f.y_plane.chunks(2).all(|s| s[0] & 0x3f == 0));
    }
    // reset() + resume at the second IRAP, and the get-image readback.
    let iraps: Vec<usize> = aus
        .iter()
        .enumerate()
        .filter(|(_, au)| hevc_is_idr(au))
        .map(|(i, _)| i)
        .collect();
    dec.reset().unwrap();
    dec.force_get_image();
    if let Some(&k) = iraps.get(1) {
        let got = decode_all(&mut dec, &packets[k..]);
        assert!(!got.is_empty());
        assert!(got.iter().all(|f| want.contains(&frame_bytes(f))));
    }
}

#[test]
fn dolby_vision_profile_5_opens_on_hevc_only() {
    // HEVC Profile 5 is accepted (the 10-bit base layer is decoded and
    // tagged IPT-PQ-c2); Profile 5 is HEVC-only, so other codecs refuse it
    // before any VA-API work.
    let hevc5 = VideoTrackInfo {
        codec: VideoCodec::Hevc,
        dolby_vision_profile: Some(5),
        ..track(1920, 1080, Vec::new(), 0)
    };
    assert!(super::vaapi_hevc::check_dolby_vision(&hevc5).is_ok());
    for codec in [VideoCodec::Av1, VideoCodec::H264] {
        let t = VideoTrackInfo {
            codec: codec.clone(),
            dolby_vision_profile: Some(5),
            ..track(1920, 1080, Vec::new(), 0)
        };
        match create_video_decoder(&t) {
            Err(PlayerError::UnsupportedCodec(msg)) => {
                assert!(msg.contains("Dolby Vision Profile 5"), "{codec:?}: {msg}")
            }
            Err(e) => panic!("{codec:?}: wrong error {e}"),
            Ok(_) => panic!("{codec:?}: Dolby Vision Profile 5 was accepted"),
        }
    }
    // Any VA-API failure for HEVC Profile 5 is about the device, never
    // a Dolby Vision refusal.
    match VaapiHevcDecoder::new(&hevc5) {
        Ok(dec) => assert!(dec.is_dolby_vision_ipt()),
        Err(e) => assert!(!e.to_string().contains("Dolby Vision"), "refused: {e}"),
    }
    if let Err(e) = create_video_decoder(&hevc5) {
        assert!(!e.to_string().contains("Dolby Vision"), "refused: {e}");
    }
    // Profiles 7 and 8 keep their backward-compatible base layer and their
    // signalled colour.
    for profile in [7, 8] {
        let t = VideoTrackInfo {
            codec: VideoCodec::Hevc,
            dolby_vision_profile: Some(profile),
            ..track(1920, 1080, Vec::new(), 0)
        };
        assert!(super::vaapi_hevc::check_dolby_vision(&t).is_ok());
        match VaapiHevcDecoder::new(&t) {
            Ok(dec) => assert!(!dec.is_dolby_vision_ipt()),
            Err(e) => assert!(
                !e.to_string().contains("Dolby Vision"),
                "profile {profile}: {e}"
            ),
        }
    }
}

#[test]
fn dolby_vision_ipt_colour_overrides_the_vui() {
    let vui = crate::bitstream::PictureColor {
        rgb: false,
        color_space: ColorSpace::Bt2020,
        transfer: TransferFunction::Sdr,
        color_range: crate::ColorRange::Limited,
        hdr_metadata: crate::HdrMetadata {
            max_cll: Some(1000),
            ..Default::default()
        },
        sar: (4, 3),
        rotation_deg: 90,
        chroma_location: crate::ChromaLocation::TopLeft,
    };
    let dv = vui.dolby_vision_ipt();
    assert_eq!(dv.chroma_location, crate::ChromaLocation::TopLeft);
    assert_eq!(
        (dv.color_space, dv.transfer, dv.color_range),
        (
            ColorSpace::DolbyVisionIpt,
            TransferFunction::Pq,
            crate::ColorRange::Full
        )
    );
    // Everything else is kept.
    assert_eq!(
        (dv.hdr_metadata, dv.sar, dv.rotation_deg),
        (vui.hdr_metadata, (4, 3), 90)
    );
}

/// A 10-bit HEVC stream flagged Dolby Vision Profile 5 decodes bit-exactly
/// (copy and zero-copy) and every picture is tagged IPT-PQ-c2 / PQ / full.
#[test]
fn hevc_dolby_vision_profile_5_tags_ipt_pq_full() {
    if !hevc_ready() {
        return;
    }
    if !libx265_10bit() {
        eprintln!("skipping Dolby Vision test: this ffmpeg's libx265 is 8-bit only");
        return;
    }
    match probe_vaapi() {
        Ok(info) if info.profiles.iter().any(|p| p == "VAProfileHEVCMain10") => {}
        _ => {
            skip("no VAProfileHEVCMain10");
            return;
        }
    }
    let (w, h) = (320, 240);
    let mut files = TempFiles(Vec::new());
    // Profile 5 VUI typically says BT.2020 / PQ / limited (or nothing):
    // the decoder must ignore it.
    let (stream, want) = make_hevc_clip(
        w,
        h,
        0.5,
        true,
        "bframes=2:keyint=15:min-keyint=15:scenecut=0:\
         colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc",
        None,
        &mut files,
    );
    let packets = annexb_packets(&hevc_access_units(&stream));
    let t = VideoTrackInfo {
        dolby_vision_profile: Some(5),
        ..hevc_track(w, h, Vec::new(), 0)
    };
    let dv = (
        ColorSpace::DolbyVisionIpt,
        TransferFunction::Pq,
        crate::ColorRange::Full,
    );
    let mut dec = VaapiHevcDecoder::new(&t).expect("Profile 5 decoder");
    assert!(dec.is_dolby_vision_ipt());
    let got = decode_all(&mut dec, &packets);
    assert_hevc_frames_match("hevc-dv5", &got, &want, w, h, PixelFormat::P010);
    for f in &got {
        assert_eq!((f.color_space, f.transfer, f.color_range), dv);
    }
    dec.reset().unwrap();
    let mut zc = Vec::new();
    for p in &packets {
        match dec.decode_dmabuf(p).expect("decode_dmabuf") {
            Some(frames) => zc.extend(frames),
            None => {
                skip("no zero-copy export");
                return;
            }
        }
    }
    zc.extend(
        dec.flush_dmabuf()
            .expect("flush_dmabuf")
            .unwrap_or_default(),
    );
    assert_eq!(zc.len(), want.len());
    for f in &zc {
        assert_eq!((f.color_space, f.transfer, f.color_range), dv);
    }
}

/// Colour fields every H.264 picture must carry, copy or zero-copy.
fn assert_h264_picture_meta(
    label: &str,
    meta: (
        ColorSpace,
        TransferFunction,
        crate::ColorRange,
        crate::HdrMetadata,
        (u32, u32),
        u16,
    ),
) {
    let (space, transfer, range, hdr, sar, rotation) = meta;
    assert_eq!(space, ColorSpace::Bt709, "{label}: VUI matrix");
    assert_eq!(range, crate::ColorRange::Full, "{label}: VUI full range");
    assert_eq!(sar, (12, 11), "{label}: VUI aspect ratio");
    // Not in the VUI: the track's values.
    assert_eq!(transfer, TransferFunction::Hlg, "{label}: track transfer");
    assert_eq!(hdr.max_cll, Some(650), "{label}: track MaxCLL");
    assert_eq!(rotation, 90, "{label}: track rotation");
}

#[test]
fn h264_vui_and_track_metadata_reach_frames() {
    if !ready() {
        return;
    }
    let (w, h) = (320, 240);
    let mut files = TempFiles(Vec::new());
    // Full range, BT.709 matrix (transfer left unspecified) and SAR 12:11.
    let (stream, _) = make_clip(
        w,
        h,
        0.5,
        &[
            "-vf",
            "setsar=12/11",
            "-color_range",
            "pc",
            "-colorspace",
            "bt709",
        ],
        &mut files,
    );
    let packets: Vec<Packet> = access_units(&stream)
        .iter()
        .enumerate()
        .map(|(i, au)| packet(bitstream::avcc_to_annexb_from(au), i, is_idr(au)))
        .collect();
    let mut t = track(w, h, Vec::new(), 0);
    t.color_space = Some(ColorSpace::Bt2020);
    t.color_range = Some(crate::ColorRange::Limited);
    t.transfer = Some(TransferFunction::Hlg);
    t.hdr_metadata.max_cll = Some(650);
    t.sar = (1, 1);
    t.rotation_deg = 90;
    let Some(mut dec) = open_decoder(&t) else {
        return;
    };
    let got = decode_all(dec.as_mut(), &packets);
    assert_eq!(got.len(), packets.len());
    for f in &got {
        assert_h264_picture_meta(
            "h264 copy",
            (
                f.color_space,
                f.transfer,
                f.color_range,
                f.hdr_metadata,
                f.sar,
                f.rotation_deg,
            ),
        );
    }
    dec.reset().unwrap();
    let mut exported = 0;
    for p in &packets {
        let Some(frames) = dec.decode_dmabuf(p).expect("decode_dmabuf") else {
            eprintln!("h264: zero-copy export unavailable; DMA-BUF metadata not checked");
            return;
        };
        for f in frames {
            exported += 1;
            assert_h264_picture_meta(
                "h264 dmabuf",
                (
                    f.color_space,
                    f.transfer,
                    f.color_range,
                    f.hdr_metadata,
                    f.sar,
                    f.rotation_deg,
                ),
            );
        }
    }
    for f in dec
        .flush_dmabuf()
        .expect("flush_dmabuf")
        .unwrap_or_default()
    {
        exported += 1;
        assert_h264_picture_meta(
            "h264 dmabuf",
            (
                f.color_space,
                f.transfer,
                f.color_range,
                f.hdr_metadata,
                f.sar,
                f.rotation_deg,
            ),
        );
    }
    assert_eq!(exported, packets.len());
}

/// Zero-copy check: export a bare surface as a DRM PRIME dma-buf.
#[test]
fn probe_dmabuf_export() {
    if !hevc_ready() {
        return;
    }
    let fourcc_str = |f: u32| String::from_utf8_lossy(&f.to_le_bytes()).into_owned();
    match probe_vaapi_dmabuf() {
        Ok(export) => {
            use std::os::fd::AsRawFd;
            eprintln!(
                "NV12 dma-buf export: {}x{} {} modifier {:#x} fd {} planes {:?}",
                export.width,
                export.height,
                fourcc_str(export.fourcc),
                export.modifier,
                export.fd.as_raw_fd(),
                export.planes
            );
            assert!(export.width >= 1280 && export.height >= 720);
            assert_eq!(export.fourcc, DRM_FORMAT_NV12);
            assert_eq!(export.planes.len(), 2);
            assert!(export.planes[0].pitch >= 1280);
            assert!(export.planes[1].offset >= export.planes[0].pitch * 720);
            assert!(export.fd.as_raw_fd() >= 0);
            // The fd is a real dma-buf: it reports a size via lseek.
            let size = unsafe { libc::lseek(export.fd.as_raw_fd(), 0, libc::SEEK_END) };
            assert!(size as u64 >= 1280 * 720 * 3 / 2, "dma-buf size {size}");
        }
        Err(e) => skip(&format!("vaExportSurfaceHandle: {e}")),
    }
    match probe_vaapi_dmabuf_with(PixelFormat::P010, 1920, 1080) {
        Ok(export) => {
            eprintln!(
                "P010 dma-buf export: {}x{} {} modifier {:#x} planes {:?}",
                export.width,
                export.height,
                fourcc_str(export.fourcc),
                export.modifier,
                export.planes
            );
            assert_eq!(export.fourcc, DRM_FORMAT_P010);
            assert!(export.planes[0].pitch >= 1920 * 2);
        }
        Err(e) => eprintln!("P010 dma-buf export unavailable: {e}"),
    }
}

// ---------------------------------------------------------------------------
// Main10 without a 10-bit encoder: a tiny PCM-only HEVC writer. Every CU is
// a 16x16 I_PCM block with 10-bit samples and loop filters off, so the
// decoded picture equals the coded samples exactly.

use crate::bitstream::hevc::tests::BitWriter;

/// `rangeTabLps` (Table 9-52), identical to libx265's `g_lpsTable`.
const RANGE_TAB_LPS: [[u8; 4]; 64] = [
    [128, 176, 208, 240],
    [128, 167, 197, 227],
    [128, 158, 187, 216],
    [123, 150, 178, 205],
    [116, 142, 169, 195],
    [111, 135, 160, 185],
    [105, 128, 152, 175],
    [100, 122, 144, 166],
    [95, 116, 137, 158],
    [90, 110, 130, 150],
    [85, 104, 123, 142],
    [81, 99, 117, 135],
    [77, 94, 111, 128],
    [73, 89, 105, 122],
    [69, 85, 100, 116],
    [66, 80, 95, 110],
    [62, 76, 90, 104],
    [59, 72, 86, 99],
    [56, 69, 81, 94],
    [53, 65, 77, 89],
    [51, 62, 73, 85],
    [48, 59, 69, 80],
    [46, 56, 66, 76],
    [43, 53, 63, 72],
    [41, 50, 59, 69],
    [39, 48, 56, 65],
    [37, 45, 54, 62],
    [35, 43, 51, 59],
    [33, 41, 48, 56],
    [32, 39, 46, 53],
    [30, 37, 43, 50],
    [29, 35, 41, 48],
    [27, 33, 39, 45],
    [26, 31, 37, 43],
    [24, 30, 35, 41],
    [23, 28, 33, 39],
    [22, 27, 32, 37],
    [21, 26, 30, 35],
    [20, 24, 29, 33],
    [19, 23, 27, 31],
    [18, 22, 26, 30],
    [17, 21, 25, 28],
    [16, 20, 23, 27],
    [15, 19, 22, 25],
    [14, 18, 21, 24],
    [14, 17, 20, 23],
    [13, 16, 19, 22],
    [12, 15, 18, 21],
    [12, 14, 17, 20],
    [11, 14, 16, 19],
    [11, 13, 15, 18],
    [10, 12, 15, 17],
    [10, 12, 14, 16],
    [9, 11, 13, 15],
    [9, 11, 12, 14],
    [8, 10, 12, 14],
    [8, 9, 11, 13],
    [7, 9, 11, 12],
    [7, 9, 10, 12],
    [7, 8, 10, 11],
    [6, 8, 9, 11],
    [6, 7, 9, 10],
    [6, 7, 8, 9],
    [2, 2, 2, 2],
];

/// CABAC arithmetic encoder (9.3.5) for MPS-only regular bins and
/// terminate bins, writing into a [`BitWriter`].
struct Cabac {
    low: u32,
    range: u32,
    outstanding: u32,
    first_bit: bool,
}

impl Cabac {
    fn new() -> Self {
        Self {
            low: 0,
            range: 510,
            outstanding: 0,
            first_bit: true,
        }
    }

    fn put_bit(&mut self, w: &mut BitWriter, b: u32) {
        if self.first_bit {
            self.first_bit = false;
        } else {
            w.u(1, b as u64);
        }
        while self.outstanding > 0 {
            w.u(1, (1 - b) as u64);
            self.outstanding -= 1;
        }
    }

    fn renorm(&mut self, w: &mut BitWriter) {
        while self.range < 256 {
            if self.low < 256 {
                self.put_bit(w, 0);
            } else if self.low >= 512 {
                self.low -= 512;
                self.put_bit(w, 1);
            } else {
                self.low -= 256;
                self.outstanding += 1;
            }
            self.range <<= 1;
            self.low <<= 1;
        }
    }

    /// Encode the MPS of a context in state `*state` (MPS-only stream).
    fn encode_mps(&mut self, w: &mut BitWriter, state: &mut usize) {
        let lps = RANGE_TAB_LPS[*state][((self.range >> 6) & 3) as usize] as u32;
        self.range -= lps;
        *state = (*state + 1).min(62);
        self.renorm(w);
    }

    /// Terminate bin; a 1 flushes (the final written bit is the stop bit).
    fn encode_terminate(&mut self, w: &mut BitWriter, bin: bool) {
        self.range -= 2;
        if bin {
            self.low += self.range;
            self.range = 2;
            self.renorm(w);
            let b = (self.low >> 9) & 1;
            self.put_bit(w, b);
            w.u(2, (((self.low >> 7) & 3) | 1) as u64);
        } else {
            self.renorm(w);
        }
    }
}

/// RBSP -> NAL unit with header and emulation prevention.
fn nal_unit(nal_type: u8, rbsp: &[u8]) -> Vec<u8> {
    let mut out = HevcNalHeader {
        nal_unit_type: nal_type,
        nuh_layer_id: 0,
        nuh_temporal_id_plus1: 1,
    }
    .to_bytes()
    .to_vec();
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}

fn write_ptl_main10(w: &mut BitWriter) {
    w.u(2, 0).f(false).u(5, 2).u(32, 1 << 29);
    w.f(true)
        .f(false)
        .f(false)
        .f(true)
        .u(43, 0)
        .u(1, 0)
        .u(8, 60);
}

/// 10-bit sample of plane `c` (0 = Y, 1 = Cb, 2 = Cr) at (x, y) in frame `f`.
fn pcm_value(c: usize, x: usize, y: usize, f: usize) -> u16 {
    let v = match c {
        0 => 64 + (x * 7 + y * 3 + f * 37) % 877,
        1 => 100 + (x * 11 + y * 5 + f * 13) % 800,
        _ => 120 + (x * 3 + y * 13 + f * 29) % 760,
    };
    v as u16
}

/// Main10 PCM stream, `CODED_W`x`CODED_H` cropped by 8 pixels right and
/// bottom, BT.2020 / PQ VUI, all-intra with reordered POCs. Returns the
/// access units (decode order) and the expected P010 frames (output order).
const CODED_W: usize = 192;
const CODED_H: usize = 128;

fn make_pcm_main10() -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let mut vps = BitWriter::new();
    vps.u(4, 0)
        .f(true)
        .f(true)
        .u(6, 0)
        .u(3, 0)
        .f(true)
        .u(16, 0xffff);
    write_ptl_main10(&mut vps);
    vps.f(true)
        .ue(1)
        .ue(1)
        .ue(0)
        .u(6, 0)
        .ue(0)
        .f(false)
        .f(false);
    let mut sps = BitWriter::new();
    sps.u(4, 0).u(3, 0).f(true);
    write_ptl_main10(&mut sps);
    sps.ue(0).ue(1).ue(CODED_W as u32).ue(CODED_H as u32);
    sps.f(true).ue(0).ue(4).ue(0).ue(4); // crop 8 right, 8 bottom
    sps.ue(2).ue(2).ue(4).f(true).ue(1).ue(1).ue(0);
    sps.ue(1).ue(0).ue(0).ue(2).ue(0).ue(0); // CTB = CB = 16, TB 4..16
    sps.f(false).f(false).f(false); // no scaling lists, AMP, SAO
    sps.f(true).u(4, 9).u(4, 9).ue(1).ue(0).f(true); // 10-bit PCM, 16x16, no loop filter
    sps.ue(0).f(false).f(false); // no RPS in SPS, no LT, no TMVP
    sps.f(false); // strong intra smoothing
    sps.f(true).f(false).f(false); // VUI
    sps.f(true)
        .u(3, 5)
        .f(false)
        .f(true)
        .u(8, 9)
        .u(8, 16)
        .u(8, 9);
    sps.f(false)
        .f(false)
        .f(false)
        .f(false)
        .f(false)
        .f(false)
        .f(false);
    sps.f(false); // sps_extension_present_flag
    let mut pps = BitWriter::new();
    pps.ue(0).ue(0).f(false).f(false).u(3, 0).f(false).f(false);
    pps.ue(0).ue(0).se(0).f(false).f(false).f(false).se(0).se(0);
    pps.f(false).f(false).f(false).f(false).f(false).f(false);
    pps.f(false).f(true).f(false).f(true); // deblocking disabled in the PPS
    pps.f(false).f(false).ue(0).f(false).f(false);
    let params = [
        nal_unit(32, &vps.trailing()),
        nal_unit(33, &sps.trailing()),
        nal_unit(34, &pps.trailing()),
    ];

    // Decode order POCs: IDR 0, then I pictures 2 1 4 3 5 (reorder depth 1).
    let pocs = [0usize, 2, 1, 4, 3, 5];
    let mut aus = Vec::new();
    for (i, &poc) in pocs.iter().enumerate() {
        let idr = i == 0;
        let mut w = BitWriter::new();
        w.f(true);
        if idr {
            w.f(false); // no_output_of_prior_pics_flag
        }
        w.ue(0).ue(2); // PPS 0, I slice
        if !idr {
            w.u(8, poc as u64).f(false).ue(0).ue(0); // empty RPS in the header
        }
        w.se(0); // slice_qp_delta
        w.u(1, 1);
        while !w.bits().is_multiple_of(8) {
            w.u(1, 0);
        }
        let mut cabac = Cabac::new();
        // part_mode, initType 0: initValue 184 at SliceQpY 26 -> MPS 1, state 0.
        let mut part_mode_state = 0usize;
        let (ctbs_x, ctbs_y) = (CODED_W / 16, CODED_H / 16);
        for cy in 0..ctbs_y {
            for cx in 0..ctbs_x {
                cabac.encode_mps(&mut w, &mut part_mode_state); // PART_2Nx2N
                cabac.encode_terminate(&mut w, true); // pcm_flag
                while !w.bits().is_multiple_of(8) {
                    w.u(1, 0); // pcm_alignment_zero_bit
                }
                for y in 0..16 {
                    for x in 0..16 {
                        w.u(10, pcm_value(0, cx * 16 + x, cy * 16 + y, poc) as u64);
                    }
                }
                for c in 1..3 {
                    for y in 0..8 {
                        for x in 0..8 {
                            w.u(10, pcm_value(c, cx * 8 + x, cy * 8 + y, poc) as u64);
                        }
                    }
                }
                cabac = Cabac::new();
                let last = cy + 1 == ctbs_y && cx + 1 == ctbs_x;
                cabac.encode_terminate(&mut w, last); // end_of_slice_segment_flag
            }
        }
        while !w.bits().is_multiple_of(8) {
            w.u(1, 0);
        }
        let slice = nal_unit(if idr { 19 } else { 1 }, &w.bytes);
        let mut au: Vec<&[u8]> = Vec::new();
        if idr {
            au.extend(params.iter().map(|p| p.as_slice()));
        }
        au.push(&slice);
        aus.push(bitstream::avcc_to_annexb_from(&au));
    }

    let (w, h) = (CODED_W - 8, CODED_H - 8);
    let mut want = Vec::new();
    for poc in 0..pocs.len() {
        let mut f = Vec::new();
        for y in 0..h {
            for x in 0..w {
                f.extend_from_slice(&(pcm_value(0, x, y, poc) << 6).to_le_bytes());
            }
        }
        for y in 0..h / 2 {
            for x in 0..w / 2 {
                for c in 1..3 {
                    f.extend_from_slice(&(pcm_value(c, x, y, poc) << 6).to_le_bytes());
                }
            }
        }
        want.push(f);
    }
    (aus, want)
}

/// Main10 HDR10 on the hardware: P010 output identical to the coded PCM
/// samples and to FFmpeg's software decode, BT.2020 / PQ from the VUI,
/// output reordering, both readback paths, reset() and flush().
#[test]
fn hevc_main10_pcm_decodes_to_p010() {
    if !hevc_ready() {
        return;
    }
    match probe_vaapi() {
        Ok(info) if info.profiles.iter().any(|p| p == "VAProfileHEVCMain10") => {}
        _ => {
            skip("no VAProfileHEVCMain10");
            return;
        }
    }
    let (aus, want) = make_pcm_main10();
    let (w, h) = ((CODED_W - 8) as u32, (CODED_H - 8) as u32);

    // FFmpeg's software decoder must agree with the coded samples.
    let mut files = TempFiles(Vec::new());
    let es = temp_path("hevc");
    let raw = temp_path("p010");
    files.0.push(es.clone());
    files.0.push(raw.clone());
    std::fs::write(&es, aus.concat()).unwrap();
    run(Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(&es)
        .args([
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "p010le",
            "-f",
            "rawvideo",
        ])
        .arg(&raw));
    let sw: Vec<Vec<u8>> = std::fs::read(&raw)
        .unwrap()
        .chunks(want[0].len())
        .map(|c| c.to_vec())
        .collect();
    assert_eq!(
        sw, want,
        "FFmpeg software decode differs from the PCM samples"
    );

    let packets: Vec<Packet> = aus
        .iter()
        .enumerate()
        .map(|(i, au)| packet(au.clone(), i, i == 0))
        .collect();
    let t = hevc_track(w, h, Vec::new(), 0);
    for force_get_image in [false, true] {
        let mut dec = VaapiHevcDecoder::new(&t).expect("decoder");
        if force_get_image {
            dec.force_get_image();
        }
        let got = decode_all(&mut dec, &packets);
        let label = if force_get_image {
            "main10-pcm-getimage"
        } else {
            "main10-pcm"
        };
        eprintln!(
            "{label}: {} frames, profile {:?}, vaDeriveImage {}",
            got.len(),
            dec.active_profile(),
            dec.uses_derive_image()
        );
        assert_eq!(dec.active_profile().as_deref(), Some("VAProfileHEVCMain10"));
        assert_eq!(dec.output_format(), Some(PixelFormat::P010));
        assert_hevc_frames_match(label, &got, &want, w, h, PixelFormat::P010);
        for f in &got {
            assert_eq!(
                (f.color_space, f.transfer),
                (ColorSpace::Bt2020, TransferFunction::Pq)
            );
            assert_eq!((f.y_stride, f.uv_stride), (w * 2, w * 2));
        }
        // Seek back to the IDR: reset, a stray non-IRAP is ignored, then
        // the whole sequence decodes again.
        dec.reset().unwrap();
        assert!(dec.decode(&packets[3]).unwrap().is_empty());
        let again = decode_all(&mut dec, &packets);
        assert_hevc_frames_match(label, &again, &want, w, h, PixelFormat::P010);
        // flush() with nothing pending returns nothing.
        assert!(dec.flush().unwrap().is_empty());
    }
}

// ---------------------------------------------------------------------------
// VP9 profiles 0 / 2 and zero-copy DMA-BUF export.

use crate::bitstream::vp9::{split_vp9_superframe, Vp9Parser, Vp9RefPool, Vp9RefSlot};

fn have_libvpx_vp9() -> bool {
    Command::new("ffmpeg")
        .args(["-hide_banner", "-h", "encoder=libvpx-vp9"])
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libvpx-vp9"))
}

fn vp9_ready(profile: &str) -> bool {
    if !have_ffmpeg() || !have_libvpx_vp9() {
        skip("ffmpeg with libvpx-vp9 not found");
        return false;
    }
    match probe_vaapi() {
        Ok(info) if info.profiles.iter().any(|p| p == profile) => true,
        Ok(info) => {
            skip(&format!("{} has no {profile}", info.device_path));
            false
        }
        Err(e) => {
            skip(&format!("{e}"));
            false
        }
    }
}

/// Encode `secs` of testsrc2 with libvpx-vp9 into WebM. `two_pass` turns
/// on alt-ref frames, which libvpx ships as hidden frames in superframes.
fn make_vp9_webm(
    w: u32,
    h: u32,
    secs: f32,
    ten_bit: bool,
    two_pass: bool,
    files: &mut TempFiles,
) -> PathBuf {
    let webm = temp_path("webm");
    let log = temp_path("vp9log");
    files.0.push(webm.clone());
    files
        .0
        .push(PathBuf::from(format!("{}-0.log", log.display())));
    let encode = |pass: Option<u32>, out: &std::path::Path| {
        let mut enc = Command::new("ffmpeg");
        enc.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg(format!("testsrc2=size={w}x{h}:rate=30"))
        .args(["-t", &secs.to_string(), "-c:v", "libvpx-vp9"]);
        if ten_bit {
            enc.args([
                "-profile:v",
                "2",
                "-pix_fmt",
                "yuv420p10le",
                "-colorspace",
                "bt2020nc",
            ]);
        } else {
            enc.args([
                "-profile:v",
                "0",
                "-pix_fmt",
                "yuv420p",
                "-colorspace",
                "bt709",
            ]);
        }
        enc.args([
            "-b:v",
            "600k",
            "-g",
            "30",
            "-deadline",
            "good",
            "-cpu-used",
            "4",
        ]);
        match pass {
            Some(p) => {
                enc.args(["-auto-alt-ref", "1", "-lag-in-frames", "25", "-pass"])
                    .arg(p.to_string())
                    .arg("-passlogfile")
                    .arg(&log);
            }
            None => {
                enc.args(["-auto-alt-ref", "0", "-lag-in-frames", "0"]);
            }
        }
        if out.as_os_str() == "-" {
            enc.args(["-f", "null", "-"]);
        } else {
            enc.args(["-f", "webm"]).arg(out);
        }
        run(&mut enc);
    };
    if two_pass {
        encode(Some(1), std::path::Path::new("-"));
        encode(Some(2), &webm);
    } else {
        encode(None, &webm);
    }
    webm
}

/// Video packets of a WebM file, through the crate's Matroska demuxer.
fn webm_packets(path: &std::path::Path) -> (VideoTrackInfo, Vec<Packet>) {
    let mut demux = crate::demux::open_file(path).expect("open WebM");
    let track = demux.info().video.clone().expect("video track");
    assert_eq!(track.codec, VideoCodec::Vp9);
    let mut packets = Vec::new();
    while let Some(p) = demux.next_packet().expect("demux") {
        if p.kind == TrackKind::Video && p.track_id == track.track_id {
            packets.push(p);
        }
    }
    (track, packets)
}

/// Write `packets` as an IVF file (for FFmpeg's reference decode).
fn write_ivf(path: &std::path::Path, w: u32, h: u32, packets: &[Packet]) {
    let mut out = Vec::new();
    out.extend_from_slice(b"DKIF");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(b"VP90");
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.extend_from_slice(&30u32.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(packets.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for (i, p) in packets.iter().enumerate() {
        out.extend_from_slice(&(p.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(i as u64).to_le_bytes());
        out.extend_from_slice(&p.data);
    }
    std::fs::write(path, out).unwrap();
}

/// FFmpeg software decode of `packets` (via IVF) as NV12 / P010 frames,
/// each a `w`x`h` picture.
fn vp9_software_frames(
    w: u32,
    h: u32,
    packets: &[Packet],
    ten_bit: bool,
    files: &mut TempFiles,
) -> Vec<Vec<u8>> {
    let ivf = temp_path("ivf");
    let raw = temp_path("yuv");
    files.0.push(ivf.clone());
    files.0.push(raw.clone());
    write_ivf(&ivf, w, h, packets);
    let mut dec = Command::new("ffmpeg");
    dec.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-c:v",
        "vp9",
        "-i",
    ])
    .arg(&ivf)
    .args([
        "-fps_mode",
        "passthrough",
        "-pix_fmt",
        if ten_bit { "p010le" } else { "nv12" },
        "-f",
        "rawvideo",
    ])
    .arg(&raw);
    run(&mut dec);
    let bps = if ten_bit { 2 } else { 1 };
    let frame_size = bps * (w * h + 2 * w.div_ceil(2) * h.div_ceil(2)) as usize;
    std::fs::read(&raw)
        .unwrap()
        .chunks(frame_size)
        .map(|c| c.to_vec())
        .collect()
}

#[derive(Debug, Default)]
struct Vp9Stats {
    superframes: usize,
    hidden: usize,
    show_existing: usize,
    keyframes: usize,
}

/// Walk `packets` with the Rust parser and reference pool; after every
/// superframe whose hidden frame refreshed a slot the visible frame did
/// not, insert a 1-byte `show_existing_frame` packet for that slot.
/// Returns the new packet list and its statistics.
fn inject_show_existing(packets: &[Packet]) -> (Vec<Packet>, Vp9Stats) {
    let mut parser = Vp9Parser::new();
    let mut pool = Vp9RefPool::new();
    let mut stats = Vp9Stats::default();
    let mut out = Vec::new();
    for p in packets {
        let frames = split_vp9_superframe(&p.data);
        if frames.len() > 1 {
            stats.superframes += 1;
        }
        let (mut hidden_slots, mut visible_slots, mut profile) = (0u8, 0u8, 0u8);
        for f in frames {
            let h = parser.parse(f, &pool).expect("VP9 header");
            profile = h.profile;
            if h.show_existing_frame {
                stats.show_existing += 1;
                continue;
            }
            stats.keyframes += h.is_keyframe() as usize;
            if h.show_frame {
                visible_slots |= h.refresh_frame_flags;
            } else {
                stats.hidden += 1;
                hidden_slots |= h.refresh_frame_flags;
            }
            pool.refresh(
                h.refresh_frame_flags,
                Vp9RefSlot {
                    width: h.width,
                    height: h.height,
                    bit_depth: h.color.bit_depth,
                    subsampling_x: h.color.subsampling_x,
                    subsampling_y: h.color.subsampling_y,
                    color_space: h.color.color_space,
                    color_range: h.color.color_range,
                    surface: 0,
                },
            );
        }
        out.push(p.clone());
        let only_hidden = hidden_slots & !visible_slots;
        if only_hidden != 0 {
            let idx = only_hidden.trailing_zeros() as u8;
            // frame_marker 2, profile bits (low, high), show_existing 1, idx.
            let byte = 0x80 | (profile & 1) << 5 | (profile >> 1) << 4 | 0x08 | idx;
            let mut extra = p.clone();
            extra.data = vec![byte];
            extra.is_keyframe = false;
            out.push(extra);
            stats.show_existing += 1;
        }
    }
    for (i, p) in out.iter_mut().enumerate() {
        p.pts_secs = i as f64 / 30.0;
        p.dts_secs = p.pts_secs;
    }
    (out, stats)
}

fn vp9_track(w: u32, h: u32) -> VideoTrackInfo {
    VideoTrackInfo {
        codec: VideoCodec::Vp9,
        ..track(w, h, Vec::new(), 0)
    }
}

fn check_vp9_profile(label: &str, w: u32, h: u32, ten_bit: bool) {
    let profile = if ten_bit {
        "VAProfileVP9Profile2"
    } else {
        "VAProfileVP9Profile0"
    };
    if !vp9_ready(profile) {
        return;
    }
    let mut files = TempFiles(Vec::new());
    let webm = make_vp9_webm(w, h, 2.0, ten_bit, true, &mut files);
    let (mut track, webm_pkts) = webm_packets(&webm);
    assert_eq!((track.width, track.height), (w, h));
    // Container-only values VP9 frames inherit: transfer, HDR metadata,
    // aspect ratio and rotation. The matrix comes from the frame header.
    track.transfer = Some(if ten_bit {
        TransferFunction::Pq
    } else {
        TransferFunction::Sdr
    });
    track.hdr_metadata.max_cll = Some(800);
    track.sar = (4, 3);
    track.rotation_deg = 270;
    track.color_space = Some(ColorSpace::Bt601);
    let (packets, stats) = inject_show_existing(&webm_pkts);
    eprintln!("{label}: {} packets, {stats:?}", packets.len());
    assert!(
        stats.superframes > 0 && stats.hidden > 0,
        "{label}: no alt-ref superframes"
    );
    assert!(stats.show_existing > 0, "{label}: no show_existing_frame");
    assert!(stats.keyframes >= 2, "{label}: expected a second key frame");
    let want = vp9_software_frames(w, h, &packets, ten_bit, &mut files);
    let format = if ten_bit {
        PixelFormat::P010
    } else {
        PixelFormat::Nv12
    };

    let mut dec = match VaapiVp9Decoder::new(&track) {
        Ok(d) => d,
        Err(e) => return skip(&format!("cannot create VP9 decoder: {e}")),
    };
    eprintln!("{label}: via {}", dec.name());
    let mut got = Vec::new();
    let mut per_packet = Vec::new();
    for p in &packets {
        let f = dec.decode(p).expect("decode");
        per_packet.push(f.len());
        got.extend(f);
    }
    got.extend(dec.flush().expect("flush"));
    assert_eq!(dec.active_profile().as_deref(), Some(profile));
    assert_eq!(dec.output_format(), Some(format));
    assert_hevc_frames_match(label, &got, &want, w, h, format);
    let expected_space = if ten_bit {
        ColorSpace::Bt2020
    } else {
        ColorSpace::Bt709
    };
    assert!(got.iter().all(|f| f.color_space == expected_space));
    assert!(got.iter().all(|f| f.transfer == track.transfer.unwrap()
        && f.color_range == crate::ColorRange::Limited
        && f.hdr_metadata.max_cll == Some(800)
        && f.sar == (4, 3)
        && f.rotation_deg == 270));
    // Shown frames keep their packet's timestamp, in order.
    assert!(got.windows(2).all(|p| p[0].pts_secs < p[1].pts_secs));

    // Seek-style recovery: reset mid-stream and resume at the second key
    // frame; also exercise the vaCreateImage + vaGetImage read-back.
    let key = packets
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, p)| p.is_keyframe && p.data.len() > 1)
        .map(|(i, _)| i)
        .expect("second key frame");
    dec.reset().unwrap();
    dec.force_get_image();
    let mut resumed = Vec::new();
    for p in &packets[key / 2..key] {
        // Inter frames before the key frame are skipped after a reset.
        resumed.extend(dec.decode(p).unwrap());
    }
    assert!(resumed.is_empty(), "{label}: output before a key frame");
    dec.reset().unwrap();
    for p in &packets[key..] {
        resumed.extend(dec.decode(p).unwrap());
    }
    assert!(!dec.uses_derive_image());
    let skip_frames: usize = per_packet[..key].iter().sum();
    assert_hevc_frames_match(
        &format!("{label} after reset"),
        &resumed,
        &want[skip_frames..],
        w,
        h,
        format,
    );
}

#[test]
fn vp9_profile0_superframes_match_software_decode() {
    check_vp9_profile("vp9-p0", 334, 190, false);
}

#[test]
fn vp9_profile2_10bit_superframes_match_software_decode() {
    check_vp9_profile("vp9-p2", 352, 288, true);
}

#[test]
fn vp9_resolution_changes_at_key_frames() {
    if !vp9_ready("VAProfileVP9Profile0") {
        return;
    }
    let mut files = TempFiles(Vec::new());
    let sizes = [(352u32, 288u32), (208, 120), (384, 216)];
    let mut packets = Vec::new();
    let mut want = Vec::new();
    for &(w, h) in &sizes {
        let webm = make_vp9_webm(w, h, 0.5, false, false, &mut files);
        let (_, pkts) = webm_packets(&webm);
        let frames = vp9_software_frames(w, h, &pkts, false, &mut files);
        assert_eq!(frames.len(), pkts.len());
        want.push(frames);
        packets.extend(pkts);
    }
    for (i, p) in packets.iter_mut().enumerate() {
        p.pts_secs = i as f64 / 30.0;
    }
    let Some(mut dec) = open_decoder(&vp9_track(sizes[0].0, sizes[0].1)) else {
        return;
    };
    let got = decode_all(dec.as_mut(), &packets);
    let mut at = 0;
    for (&(w, h), want) in sizes.iter().zip(&want) {
        let part = &got[at..(at + want.len()).min(got.len())];
        assert_hevc_frames_match(&format!("vp9 {w}x{h}"), part, want, w, h, PixelFormat::Nv12);
        at += want.len();
    }
    assert_eq!(at, got.len());
}

/// `frame` (a shown, not error-resilient profile 0 inter frame) with its
/// size taken from the header, `w`x`h`, instead of from a reference.
fn with_explicit_size(frame: &[u8], w: u32, h: u32) -> Vec<u8> {
    // frame_marker .. ref_frame_sign_bias[2], then found_ref[0].
    const FOUND_REF: usize = 30;
    let bit = |i: usize| frame[i / 8] >> (7 - i % 8) & 1;
    assert_eq!(bit(FOUND_REF), 1, "the size comes from the first reference");
    let mut bits: Vec<u8> = (0..FOUND_REF).map(bit).collect();
    bits.extend([0, 0, 0]);
    for v in [w - 1, h - 1] {
        bits.extend((0..16).rev().map(|i| (v >> i & 1) as u8));
    }
    bits.extend((FOUND_REF + 1..frame.len() * 8).map(bit));
    bits.chunks(8)
        .map(|c| c.iter().enumerate().fold(0, |b, (i, v)| b | v << (7 - i)))
        .collect()
}

/// A picture that outgrows the session between key frames is a stream this
/// decoder cannot follow, not a quiet wait for the next key frame.
#[test]
fn vp9_growing_between_key_frames_is_refused() {
    if !vp9_ready("VAProfileVP9Profile0") {
        return;
    }
    let mut files = TempFiles(Vec::new());
    let webm = make_vp9_webm(208, 120, 0.5, false, false, &mut files);
    let (track, packets) = webm_packets(&webm);
    let Some(mut dec) = open_decoder(&track) else {
        return;
    };
    for p in &packets[..3] {
        assert_eq!(dec.decode(p).expect("decode").len(), 1);
    }
    let grown = Packet {
        data: with_explicit_size(&packets[3].data, 352, 240),
        ..packets[3].clone()
    };
    assert!(matches!(
        dec.decode(&grown),
        Err(crate::PlayerError::UnsupportedCodec(_))
    ));
    // Without anyone to take over, the next key frame brings it back.
    assert!(dec.decode(&packets[4]).expect("skipped").is_empty());
    assert_eq!(dec.decode(&packets[0]).expect("key frame").len(), 1);
}

const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x4008_6200;
const DMA_BUF_SYNC_READ: u64 = 1;
const DMA_BUF_SYNC_END: u64 = 4;

/// Visible bytes of a zero-copy frame in FFmpeg's rawvideo layout, read
/// through a CPU mapping of the dma-buf; `None` if it cannot be mapped.
fn dmabuf_bytes(f: &ZeroCopyFrame) -> Option<Vec<u8>> {
    use std::os::fd::AsRawFd;
    let fd = f.dmabuf.fd.as_raw_fd();
    let size = unsafe { libc::lseek(fd, 0, libc::SEEK_END) };
    if size <= 0 {
        return None;
    }
    let size = size as usize;
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return None;
    }
    let mut sync = DMA_BUF_SYNC_READ;
    unsafe {
        libc::ioctl(fd, DMA_BUF_IOCTL_SYNC, &mut sync);
    }
    // SAFETY: `size` bytes are mapped read-only until munmap below.
    let data = unsafe { std::slice::from_raw_parts(ptr as *const u8, size) };
    let bps = if f.format == PixelFormat::P010 { 2 } else { 1 };
    let (w, h) = (f.display_width as usize, f.display_height as usize);
    let planes = [
        (f.dmabuf.planes[0], w * bps, h),
        (f.dmabuf.planes[1], w.div_ceil(2) * 2 * bps, h.div_ceil(2)),
    ];
    let mut out = Vec::new();
    let mut ok = true;
    for (plane, row, rows) in planes {
        for r in 0..rows {
            let start = plane.offset as usize + r * plane.pitch as usize;
            match data.get(start..start + row) {
                Some(bytes) => out.extend_from_slice(bytes),
                None => ok = false,
            }
        }
    }
    let mut sync = DMA_BUF_SYNC_READ | DMA_BUF_SYNC_END;
    unsafe {
        libc::ioctl(fd, DMA_BUF_IOCTL_SYNC, &mut sync);
        libc::munmap(ptr, size);
    }
    ok.then_some(out)
}

fn check_zero_copy_frame(label: &str, f: &ZeroCopyFrame, w: u32, h: u32, format: PixelFormat) {
    use std::os::fd::AsRawFd;
    let (fourcc, bps) = match format {
        PixelFormat::P010 => (DRM_FORMAT_P010, 2),
        _ => (DRM_FORMAT_NV12, 1),
    };
    assert_eq!(f.format, format, "{label}: format");
    assert_eq!((f.display_width, f.display_height), (w, h), "{label}: size");
    let d = &f.dmabuf;
    assert_eq!(d.fourcc, fourcc, "{label}: fourcc");
    assert_eq!(
        d.modifier, 0,
        "{label}: modifier is not DRM_FORMAT_MOD_LINEAR"
    );
    assert_eq!(d.planes.len(), 2, "{label}: planes");
    assert!(
        d.width >= w && d.height >= h,
        "{label}: surface {}x{}",
        d.width,
        d.height
    );
    assert!(d.planes[0].pitch >= w * bps, "{label}: luma pitch");
    assert!(
        d.planes[1].pitch >= w.div_ceil(2) * 2 * bps,
        "{label}: chroma pitch"
    );
    assert!(
        d.planes[1].offset >= d.planes[0].offset + d.planes[0].pitch * h,
        "{label}: chroma offset {} overlaps luma",
        d.planes[1].offset
    );
    assert!(d.fd.as_raw_fd() >= 0);
}

/// Decode with `decode_dmabuf` / `flush_dmabuf`, validate every export and
/// compare its pixels with `want`. Like a renderer, each frame is checked
/// on arrival, and the last `OUTPUT_HOLD` exports are re-checked after
/// every call: their surfaces must not be reused while held.
fn check_dmabuf_decode(
    label: &str,
    dec: &mut dyn VideoDecoder,
    packets: &[Packet],
    want: &[Vec<u8>],
    w: u32,
    h: u32,
    format: PixelFormat,
) {
    let hold = zerocopy::OUTPUT_HOLD;
    let mut window: std::collections::VecDeque<(usize, ZeroCopyFrame)> = Default::default();
    let mut count = 0usize;
    let mut mapped = true;
    let mut pts = Vec::new();
    let mut accept =
        |frames: Vec<ZeroCopyFrame>,
         window: &mut std::collections::VecDeque<(usize, ZeroCopyFrame)>| {
            for f in frames {
                check_zero_copy_frame(&format!("{label} frame {count}"), &f, w, h, format);
                pts.push(f.pts_secs);
                window.push_back((count, f));
                count += 1;
            }
            while window.len() > hold {
                window.pop_front();
            }
            for (i, f) in window.iter() {
                match dmabuf_bytes(f) {
                    Some(bytes) => {
                        let reference = want.get(*i).expect("more frames than the software decode");
                        if &bytes != reference {
                            let diff = bytes.iter().zip(reference).filter(|(a, b)| a != b).count();
                            panic!("{label}: dma-buf frame {i} differs in {diff} bytes");
                        }
                    }
                    None => mapped = false,
                }
            }
        };
    for p in packets {
        let frames = dec
            .decode_dmabuf(p)
            .expect("decode_dmabuf")
            .unwrap_or_else(|| panic!("{label}: decode_dmabuf unsupported"));
        accept(frames, &mut window);
    }
    let rest = dec
        .flush_dmabuf()
        .expect("flush_dmabuf")
        .unwrap_or_else(|| panic!("{label}: flush_dmabuf unsupported"));
    accept(rest, &mut window);
    assert_eq!(count, want.len(), "{label}: frame count");
    if !mapped {
        eprintln!("{label}: dma-buf not CPU-mappable; pixel check skipped");
    }
    // The copy path still works on the same decoder after zero-copy calls,
    // and emits the same pictures with the same timestamps.
    dec.reset().unwrap();
    let copied = decode_all(dec, packets);
    assert_hevc_frames_match(&format!("{label} copy"), &copied, want, w, h, format);
    let copied_pts: Vec<f64> = copied.iter().map(|f| f.pts_secs).collect();
    assert_eq!(
        pts, copied_pts,
        "{label}: timestamps differ from the copy path"
    );
}

#[test]
fn zero_copy_dmabuf_h264() {
    if !ready() {
        return;
    }
    let (w, h) = (320, 240);
    let mut files = TempFiles(Vec::new());
    let (stream, want) = make_clip(
        w,
        h,
        1.0,
        &["-profile:v", "high", "-bf", "3", "-refs", "4", "-g", "15"],
        &mut files,
    );
    let packets: Vec<Packet> = access_units(&stream)
        .iter()
        .enumerate()
        .map(|(i, au)| packet(bitstream::avcc_to_annexb_from(au), i, is_idr(au)))
        .collect();
    let Some(mut dec) = open_decoder(&track(w, h, Vec::new(), 0)) else {
        return;
    };
    check_dmabuf_decode(
        "h264-dmabuf",
        dec.as_mut(),
        &packets,
        &want,
        w,
        h,
        PixelFormat::Nv12,
    );
}

#[test]
fn zero_copy_dmabuf_hevc() {
    if !hevc_ready() {
        return;
    }
    let (w, h) = (320, 240);
    let mut files = TempFiles(Vec::new());
    let (stream, want) = make_hevc_clip(
        w,
        h,
        1.0,
        false,
        "bframes=4:b-pyramid=1:ref=4:keyint=30:min-keyint=30:scenecut=0",
        None,
        &mut files,
    );
    let packets = annexb_packets(&hevc_access_units(&stream));
    let Some(mut dec) = open_decoder(&hevc_track(w, h, Vec::new(), 0)) else {
        return;
    };
    check_dmabuf_decode(
        "hevc-dmabuf",
        dec.as_mut(),
        &packets,
        &want,
        w,
        h,
        PixelFormat::Nv12,
    );
}

#[test]
fn zero_copy_dmabuf_vp9_profiles_0_and_2() {
    for (ten_bit, profile) in [
        (false, "VAProfileVP9Profile0"),
        (true, "VAProfileVP9Profile2"),
    ] {
        if !vp9_ready(profile) {
            return;
        }
        let (w, h) = (320, 180);
        let mut files = TempFiles(Vec::new());
        let webm = make_vp9_webm(w, h, 1.5, ten_bit, true, &mut files);
        let (track, pkts) = webm_packets(&webm);
        let (packets, stats) = inject_show_existing(&pkts);
        assert!(
            stats.hidden > 0 && stats.show_existing > 0,
            "{profile}: {stats:?}"
        );
        let want = vp9_software_frames(w, h, &packets, ten_bit, &mut files);
        let Some(mut dec) = open_decoder(&track) else {
            return;
        };
        let format = if ten_bit {
            PixelFormat::P010
        } else {
            PixelFormat::Nv12
        };
        check_dmabuf_decode(
            &format!("vp9-dmabuf {profile}"),
            dec.as_mut(),
            &packets,
            &want,
            w,
            h,
            format,
        );
    }
}

// ---------------------------------------------------------------------------
// AV1 Main (8 / 10-bit), copy and zero-copy paths.

use crate::bitstream::av1::{self as av1, Av1Parser};

fn have_libaom() -> bool {
    have_ffmpeg()
        && Command::new("ffmpeg")
            .args(["-hide_banner", "-h", "encoder=libaom-av1"])
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("libaom-av1"))
}

/// Whether the render node offers AV1 decoding (skips with a message when
/// it does not).
fn av1_va_ready() -> bool {
    match probe_vaapi() {
        Ok(info) if info.profiles.iter().any(|p| p == "VAProfileAV1Profile0") => true,
        Ok(info) => {
            skip(&format!("{} has no VAProfileAV1Profile0", info.device_path));
            false
        }
        Err(e) => {
            skip(&format!("{e}"));
            false
        }
    }
}

/// Encode `secs` of testsrc2 with libaom (alt-ref frames on, so hidden
/// frames come back through `show_existing_frame`, 2x1 tiles, a key frame
/// every 20 frames) as a low-overhead OBU stream; returns the temporal
/// units and FFmpeg's software decode as NV12 / P010 frames.
fn make_av1_clip(
    w: u32,
    h: u32,
    secs: f32,
    ten_bit: bool,
    files: &mut TempFiles,
) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let obu = temp_path("obu");
    let raw = temp_path("yuv");
    files.0.push(obu.clone());
    files.0.push(raw.clone());
    let mut enc = Command::new("ffmpeg");
    enc.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
    ])
    .arg(format!("testsrc2=size={w}x{h}:rate=30"))
    .args(["-t", &secs.to_string(), "-c:v", "libaom-av1"])
    .args(["-pix_fmt", if ten_bit { "yuv420p10le" } else { "yuv420p" }])
    .args(if ten_bit {
        [
            "-colorspace",
            "bt2020nc",
            "-color_primaries",
            "bt2020",
            "-color_trc",
            "smpte2084",
        ]
    } else {
        [
            "-colorspace",
            "bt709",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
        ]
    })
    .args([
        "-b:v",
        "300k",
        "-cpu-used",
        "8",
        "-g",
        "20",
        "-lag-in-frames",
        "16",
        "-auto-alt-ref",
        "1",
        "-tile-columns",
        "1",
        "-row-mt",
        "0",
        "-f",
        "obu",
    ])
    .arg(&obu);
    run(&mut enc);
    let mut dec = Command::new("ffmpeg");
    dec.args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(&obu)
        .args([
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            if ten_bit { "p010le" } else { "nv12" },
            "-f",
            "rawvideo",
        ])
        .arg(&raw);
    run(&mut dec);
    let bps = if ten_bit { 2 } else { 1 };
    let frame_size = bps * (w * h + 2 * w.div_ceil(2) * h.div_ceil(2)) as usize;
    let want = std::fs::read(&raw)
        .unwrap()
        .chunks(frame_size)
        .map(|c| c.to_vec())
        .collect();
    (av1_temporal_units(&std::fs::read(&obu).unwrap()), want)
}

/// Split a low-overhead OBU stream at its temporal delimiters.
fn av1_temporal_units(stream: &[u8]) -> Vec<Vec<u8>> {
    let mut units: Vec<Vec<u8>> = Vec::new();
    let mut pos = 0;
    while pos < stream.len() {
        let (obu, len) = av1::parse_obu(&stream[pos..]).expect("OBU");
        if obu.obu_type == av1::OBU_TEMPORAL_DELIMITER || units.is_empty() {
            units.push(Vec::new());
        }
        units
            .last_mut()
            .unwrap()
            .extend_from_slice(&stream[pos..pos + len]);
        pos += len;
    }
    units
}

/// Walk `units` with the Rust parser: the number of shown frames, hidden
/// frames, `show_existing_frame` headers and key frames.
fn av1_stream_stats(units: &[Vec<u8>]) -> (usize, usize, usize, usize) {
    let mut parser = Av1Parser::new();
    let (mut shown, mut hidden, mut existing, mut keys) = (0, 0, 0, 0);
    for tu in units {
        for obu in av1::split_obus(tu).unwrap() {
            match obu.obu_type {
                av1::OBU_SEQUENCE_HEADER => {
                    parser.set_sequence_header(obu.payload).unwrap();
                }
                av1::OBU_FRAME | av1::OBU_FRAME_HEADER => {
                    let h = parser
                        .parse_frame_header(obu.payload, obu.temporal_id, obu.spatial_id)
                        .unwrap();
                    if h.show_existing_frame {
                        existing += 1;
                        shown += 1;
                    } else {
                        if h.show_frame {
                            shown += 1;
                        } else {
                            hidden += 1;
                        }
                        keys += usize::from(h.frame_type == av1::KEY_FRAME);
                    }
                    parser.finish_frame(&h);
                }
                _ => {}
            }
        }
    }
    (shown, hidden, existing, keys)
}

fn av1_track(w: u32, h: u32) -> VideoTrackInfo {
    VideoTrackInfo {
        codec: VideoCodec::Av1,
        ..track(w, h, Vec::new(), 0)
    }
}

fn av1_packets(units: &[Vec<u8>]) -> Vec<Packet> {
    units
        .iter()
        .enumerate()
        .map(|(i, tu)| {
            let key = av1::split_obus(tu)
                .unwrap()
                .iter()
                .any(|o| o.obu_type == av1::OBU_SEQUENCE_HEADER);
            packet(tu.clone(), i, key)
        })
        .collect()
}

fn check_av1(label: &str, w: u32, h: u32, ten_bit: bool) {
    if !have_libaom() {
        return skip("ffmpeg with libaom-av1 not found");
    }
    let mut files = TempFiles(Vec::new());
    let (units, want) = make_av1_clip(w, h, 1.5, ten_bit, &mut files);
    // The stream exercises hidden frames and a second key frame, and the
    // parser sees exactly the frames FFmpeg shows (one per temporal unit).
    let (shown, hidden, existing, keys) = av1_stream_stats(&units);
    eprintln!(
        "{label}: {} TUs, {shown} shown, {hidden} hidden, {existing} shown existing, {keys} key",
        units.len()
    );
    assert_eq!(shown, want.len(), "{label}: shown frames");
    assert_eq!(units.len(), want.len(), "{label}: one shown frame per TU");
    assert!(hidden > 0 && existing > 0, "{label}: no alt-ref frames");
    assert!(keys >= 2, "{label}: expected a second key frame");
    if !av1_va_ready() {
        return;
    }
    let packets = av1_packets(&units);
    let mut track = av1_track(w, h);
    track.sar = (4, 3);
    track.rotation_deg = 90;
    track.hdr_metadata.max_cll = Some(650);
    let format = if ten_bit {
        PixelFormat::P010
    } else {
        PixelFormat::Nv12
    };
    let mut dec = match VaapiAv1Decoder::new(&track) {
        Ok(d) => d,
        Err(e) => return skip(&format!("cannot create AV1 decoder: {e}")),
    };
    eprintln!("{label}: via {}", dec.name());
    let got = decode_all(&mut dec, &packets);
    assert_eq!(
        dec.active_profile().as_deref(),
        Some("VAProfileAV1Profile0")
    );
    assert_eq!(dec.output_format(), Some(format));
    assert_hevc_frames_match(label, &got, &want, w, h, format);
    let (space, transfer) = if ten_bit {
        (ColorSpace::Bt2020, TransferFunction::Pq)
    } else {
        (ColorSpace::Bt709, TransferFunction::Sdr)
    };
    assert!(got.iter().all(|f| f.color_space == space
        && f.transfer == transfer
        && f.color_range == crate::ColorRange::Limited
        && f.hdr_metadata.max_cll == Some(650)
        && f.sar == (4, 3)
        && f.rotation_deg == 90));
    assert!(got.windows(2).all(|p| p[0].pts_secs < p[1].pts_secs));

    // Reset and resume at the second key frame via vaGetImage.
    let key = packets
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, p)| p.is_keyframe)
        .map(|(i, _)| i)
        .expect("second key frame");
    dec.reset().unwrap();
    dec.force_get_image();
    let mut resumed = Vec::new();
    for p in &packets[key / 2..key] {
        resumed.extend(dec.decode(p).unwrap());
    }
    assert!(resumed.is_empty(), "{label}: output before a key frame");
    dec.reset().unwrap();
    for p in &packets[key..] {
        resumed.extend(dec.decode(p).unwrap());
    }
    assert!(!dec.uses_derive_image());
    assert_hevc_frames_match(
        &format!("{label} after reset"),
        &resumed,
        &want[key..],
        w,
        h,
        format,
    );

    // Seek floor: everything before it is decoded but not output.
    dec.reset().unwrap();
    dec.set_seek_floor(Some(packets[key + 5].pts_secs));
    let floored = decode_all(&mut dec, &packets[key..]);
    let floor = packets[key + 5].pts_secs;
    assert!(!floored.is_empty(), "{label}: nothing after the seek floor");
    assert!(floored.iter().all(|f| f.pts_secs + 0.15 >= floor));
    assert!(
        floored.len() < want.len() - key,
        "{label}: seek floor ignored"
    );

    let mut fresh = VaapiAv1Decoder::new(&track).expect("second AV1 decoder");
    check_dmabuf_decode(
        &format!("{label} dmabuf"),
        &mut fresh,
        &packets,
        &want,
        w,
        h,
        format,
    );
}

#[test]
fn av1_main_8bit_matches_software_decode() {
    check_av1("av1-8bit", 336, 192, false);
}

#[test]
fn av1_main_10bit_matches_software_decode() {
    check_av1("av1-10bit", 320, 180, true);
}

#[test]
fn av1_decoder_is_selected_for_av1_tracks() {
    if !av1_va_ready() {
        // Without the profile the factory must refuse cleanly.
        let Err(e) = create_video_decoder(&av1_track(64, 64)) else {
            panic!("AV1 decoder created without VAProfileAV1Profile0");
        };
        eprintln!("AV1 refused as expected: {e}");
        return;
    }
    let dec = create_video_decoder(&av1_track(64, 64)).expect("AV1 decoder");
    assert!(dec.name().starts_with("vaapi-av1"));
}
