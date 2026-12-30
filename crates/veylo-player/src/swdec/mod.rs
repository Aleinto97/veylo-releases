//! Video on the processor, all by our own code: where a device has no chip for a codec or a kind of it (AV1 on
//! older ones, H.264 of 10 bits), where the chip fails in the middle of a film, and on every system alike.
//!
//! MPEG-1 and MPEG-2 ([`mpeg2`]), MPEG-4 ([`mpeg4`]), VC-1 ([`vc1`]), H.264 ([`h264`]), HEVC ([`hevc`]), VP8
//! ([`vp8`]), VP9 ([`vp9`]) and AV1 ([`av1`]).
//!
//! Pictures come out as those of the chips do: 4:2:0, of 8 bits as [`Nv12`] and deeper ones as
//! [`P010`] (their value in the upper bits). What the stream says of its colours counts, and what
//! it does not say its container tells.
//!
//! [`Nv12`]: crate::PixelFormat::Nv12
//! [`P010`]: crate::PixelFormat::P010

pub(crate) mod av1;
mod bands;
mod between;
mod boolean;
#[cfg(test)]
mod clips;
mod codes;
mod cosine;
mod grain;
pub(crate) mod h264;
mod halves;
pub(crate) mod hevc;
mod kit;
mod lanes;
pub(crate) mod mpeg2;
pub(crate) mod mpeg4;
mod noise;
pub(crate) mod pack;
pub mod pictures;
mod reel;
mod rows;
mod smooth;
mod threads;
mod times;
pub(crate) mod vc1;
pub(crate) mod vp8;
pub(crate) mod vp9;

use crate::bitstream::{ColorSignal, PictureColor};
use crate::{ColorSpace, PlayerError, Result, VideoCodec, VideoDecoder, VideoTrackInfo};

pub use av1::Av1Decoder;
pub use h264::H264Decoder;
pub use hevc::HevcDecoder;
pub use mpeg2::Mpeg2Decoder;
pub use mpeg4::Mpeg4Decoder;
pub use vc1::Vc1Decoder;
pub use vp8::Vp8Decoder;
pub use vp9::Vp9Decoder;

/// A decoder on the processor for `track`.
///
/// Dolby Vision's profile 5 is taken only in HEVC, whose pictures are then marked as what they are
/// ([`ColorSpace::DolbyVisionIpt`]).
pub fn open_software(track: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
    crate::hwdec::check_dolby_vision(track)?;
    Ok(match track.codec {
        VideoCodec::H264 => Box::new(H264Decoder::new(track)?),
        VideoCodec::Hevc => Box::new(HevcDecoder::new(track)?),
        VideoCodec::Vp9 => Box::new(Vp9Decoder::new(track)?),
        VideoCodec::Av1 => Box::new(Av1Decoder::new(track)?),
        ref codec if vp8::is_vp8(codec) => Box::new(Vp8Decoder::new(track)?),
        ref codec if mpeg2::is_mpeg2(codec) => Box::new(Mpeg2Decoder::new(track)?),
        ref codec if mpeg4::is_mpeg4(codec) => Box::new(Mpeg4Decoder::new(track)?),
        ref codec if vc1::is_vc1(codec) => Box::new(Vc1Decoder::new(track)?),
        ref other => {
            return Err(PlayerError::UnsupportedCodec(format!(
                "no software decoder for {other:?}"
            )))
        }
    })
}

fn decode_error(msg: impl Into<String>) -> PlayerError {
    PlayerError::Bitstream(msg.into())
}

/// Pictures this far before the seek floor only rebuild references and
/// are dropped without being packed.
fn below_seek_floor(floor: Option<f64>, pts_secs: f64) -> bool {
    floor.is_some_and(|f| pts_secs < f - 0.001)
}

// ---------------------------------------------------------------------------
// Colour
// ---------------------------------------------------------------------------

/// SD/HD matrix convention for streams that do not state one.
fn guess_color_space(height: u32) -> ColorSpace {
    if height <= 576 {
        ColorSpace::Bt601
    } else {
        ColorSpace::Bt709
    }
}

/// Final picture description: bitstream values over the container's, then
/// defaults; Dolby Vision Profile 5 is always full-range IPT-PQ-c2.
fn resolve_color(bitstream: &ColorSignal, track: &VideoTrackInfo, height: u32) -> PictureColor {
    let color = bitstream
        .or(&ColorSignal::from_track(track))
        .resolve(guess_color_space(height));
    if track.dolby_vision_ipt() {
        color.dolby_vision_ipt()
    } else {
        color
    }
}

#[cfg(test)]
mod tests {
    //! Live tests: short clips that `ffmpeg` encodes, read by the crate's own
    //! demuxers, whose every picture is compared with FFmpeg's. They skip
    //! (with a message) where ffmpeg or an encoder is missing, unless
    //! `VEYLO_REQUIRE_SWDEC=1` is set.

    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::bitstream;
    use crate::{ColorRange, Packet, PixelFormat, TrackKind, TransferFunction, VideoFrame};

    #[test]
    fn what_lies_before_the_place_of_a_jump() {
        assert!(!below_seek_floor(None, 0.0));
        assert!(below_seek_floor(Some(10.0), 9.99));
        assert!(!below_seek_floor(Some(10.0), 9.9995));
        assert!(!below_seek_floor(Some(10.0), 12.0));
    }

    /// Colour description from ITU-T H.273 codes (2 = unspecified). The range
    /// counts as signalled when the flag is set or a colour description is
    /// present (both live in the same VUI / colour config block).
    fn signal_from_h273(matrix: u8, transfer: u8, full_range: bool) -> ColorSignal {
        let described = matrix != 2 || transfer != 2;
        ColorSignal {
            color_space: bitstream::color_space_from_matrix(matrix),
            transfer: bitstream::transfer_from_characteristics(transfer),
            color_range: (full_range || described)
                .then(|| bitstream::color_range_from_flag(full_range)),
            ..Default::default()
        }
    }
    #[test]
    fn colour_resolution_prefers_bitstream_and_handles_dolby_vision_5() {
        let mut track = test_track(VideoCodec::Hevc);
        track.color_space = Some(ColorSpace::Bt2020);
        track.transfer = Some(TransferFunction::Hlg);
        let s = signal_from_h273(1, 16, false);
        let c = resolve_color(&s, &track, 1080);
        assert_eq!(
            (c.color_space, c.transfer, c.color_range),
            (ColorSpace::Bt709, TransferFunction::Pq, ColorRange::Limited)
        );
        // Unspecified codes fall back to the container, then the SD guess.
        let c = resolve_color(&signal_from_h273(2, 2, false), &track, 480);
        assert_eq!(
            (c.color_space, c.transfer),
            (ColorSpace::Bt2020, TransferFunction::Hlg)
        );
        track.color_space = None;
        assert_eq!(
            resolve_color(&ColorSignal::default(), &track, 480).color_space,
            ColorSpace::Bt601
        );
        track.dolby_vision_profile = Some(5);
        let c = resolve_color(&s, &track, 1080);
        assert_eq!(
            (c.color_space, c.transfer, c.color_range),
            (
                ColorSpace::DolbyVisionIpt,
                TransferFunction::Pq,
                ColorRange::Full
            )
        );
    }

    #[test]
    fn open_software_refuses_unknown_codecs_and_dv5_outside_hevc() {
        assert!(matches!(
            open_software(&test_track(VideoCodec::Unknown("mpeg1".into()))),
            Err(PlayerError::UnsupportedCodec(_))
        ));
        let mut t = test_track(VideoCodec::Av1);
        t.dolby_vision_profile = Some(5);
        assert!(matches!(
            open_software(&t),
            Err(PlayerError::UnsupportedCodec(_))
        ));
    }

    fn test_track(codec: VideoCodec) -> VideoTrackInfo {
        VideoTrackInfo {
            track_id: 1,
            codec,
            width: 320,
            height: 180,
            fps: 30.0,
            timescale: 1000,
            duration_secs: 1.0,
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

    // ---- live decoding -------------------------------------------------

    fn require() -> bool {
        std::env::var("VEYLO_REQUIRE_SWDEC").is_ok_and(|v| v == "1")
    }

    fn skip(why: &str) {
        assert!(
            !require(),
            "software decode test required but unavailable: {why}"
        );
        eprintln!("skipping software decode test: {why}");
    }

    fn have_encoder(name: &str) -> bool {
        Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .output()
            .is_ok_and(|o| {
                o.status.success()
                    && String::from_utf8_lossy(&o.stdout)
                        .split_whitespace()
                        .any(|w| w == name)
            })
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

    fn temp_path(files: &mut TempFiles, ext: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("veylo-swdec-{}-{n}.{ext}", std::process::id()));
        files.0.push(p.clone());
        p
    }

    fn run(cmd: &mut Command) -> bool {
        let Ok(out) = cmd.output() else {
            eprintln!("no ffmpeg here");
            return false;
        };
        if !out.status.success() {
            eprintln!("ffmpeg failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        out.status.success()
    }

    struct Clip {
        packets: Vec<Packet>,
        track: VideoTrackInfo,
        /// FFmpeg's decode: (Y, UV) per frame in display order.
        reference: Vec<(Vec<u8>, Vec<u8>)>,
    }

    /// Encode `secs` of testsrc2 at 320x180 into Matroska with `codec`
    /// and `pix_fmt`, demux it with the crate's demuxer and decode it with
    /// FFmpeg to NV12 / P010 for reference. (Of more chroma than that FFmpeg
    /// gives what there is, and `shrunk` makes it less.)
    fn make_clip(
        codec_args: &[&str],
        pix_fmt: &str,
        secs: f32,
        files: &mut TempFiles,
    ) -> Option<Clip> {
        let (w, h) = (320usize, 180usize);
        let mkv = temp_path(files, "mkv");
        let raw = temp_path(files, "yuv");
        let ok = run(Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
            ])
            .arg(format!("testsrc2=size={w}x{h}:rate=30"))
            .args(["-t", &secs.to_string(), "-pix_fmt", pix_fmt])
            .args(codec_args)
            .arg(&mkv));
        // FFmpeg silently falls back to a pixel format the encoder supports
        // (e.g. an 8-bit-only libx265), so check what was really written.
        if !ok || encoded_pix_fmt(&mkv).as_deref() != Some(pix_fmt) {
            return None;
        }
        let high = pix_fmt.contains("10");
        let halved = match pix_fmt {
            _ if pix_fmt.contains("444") => Some([0, 0]),
            _ if pix_fmt.contains("422") => Some([1, 0]),
            _ => None,
        };
        let theirs = match halved {
            Some(_) => pix_fmt,
            None if high => "p010le",
            None => "nv12",
        };
        // `unaligned`: a crop on the left to the column, whatever the version.
        assert!(run(Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(["-flags", "unaligned", "-i"])
            .arg(&mkv)
            .args([
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                theirs,
                "-f",
                "rawvideo"
            ])
            .arg(&raw)));
        let bps = if high { 2 } else { 1 };
        let y_size = w * h * bps;
        let [across, down] = halved.unwrap_or([1, 1]);
        let uv_size = 2 * w.div_ceil(1 << across) * h.div_ceil(1 << down) * bps;
        let raw = std::fs::read(&raw).unwrap();
        let pictures = raw.chunks_exact(y_size + uv_size);
        let reference = pictures.map(|c| match halved {
            Some(halved) => shrunk(c, (w, h), halved, high),
            None => (c[..y_size].to_vec(), c[y_size..].to_vec()),
        });
        let reference = reference.collect();
        let (packets, track) = demux_video(&mkv);
        Some(Clip {
            packets,
            track,
            reference,
        })
    }

    /// Three planes with more chroma than films have, as ours are packed: a line of chroma is the mean of two, and
    /// a sample every other one with half of its neighbours.
    fn shrunk(
        raw: &[u8],
        (w, h): (usize, usize),
        halved: [usize; 2],
        high: bool,
    ) -> (Vec<u8>, Vec<u8>) {
        let sample = |i: usize| match high {
            true => u32::from(u16::from_le_bytes([raw[2 * i], raw[2 * i + 1]])),
            false => u32::from(raw[i]),
        };
        let bytes = |v: u32| match high {
            true => ((v as u16) << 6).to_le_bytes().to_vec(),
            false => vec![v as u8],
        };
        let (wide, lines) = (w >> halved[0], h >> halved[1]);
        let chroma = |c: usize, x: usize, y: usize| {
            let line = |x: usize| {
                let of = |y: usize| sample(w * h + c * wide * lines + y * wide + x);
                (of(2 * y) + of(2 * y + 1) + 1) >> 1
            };
            match halved[0] {
                1 => line(x),
                _ => {
                    let (before, after) = ((2 * x).max(1) - 1, (2 * x + 1).min(wide - 1));
                    (line(before) + 2 * line(2 * x) + line(after) + 2) >> 2
                }
            }
        };
        let luma = (0..w * h).flat_map(|i| bytes(sample(i))).collect();
        let places = (0..h / 2).flat_map(|y| (0..w / 2).map(move |x| (x, y)));
        let pairs = places.flat_map(|(x, y)| [bytes(chroma(0, x, y)), bytes(chroma(1, x, y))]);
        (luma, pairs.flatten().collect())
    }

    fn encoded_pix_fmt(path: &Path) -> Option<String> {
        let out = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=pix_fmt",
                "-of",
                "default=nw=1:nk=1",
            ])
            .arg(path)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    fn demux_video(path: &Path) -> (Vec<Packet>, VideoTrackInfo) {
        let mut demuxer = crate::demux::open_file(path).expect("demux clip");
        let track = demuxer.info().video.clone().expect("video track");
        let mut packets = Vec::new();
        while let Some(p) = demuxer.next_packet().expect("read packet") {
            if p.kind == TrackKind::Video && p.track_id == track.track_id {
                packets.push(p);
            }
        }
        (packets, track)
    }

    fn decode_all(dec: &mut dyn VideoDecoder, packets: &[Packet]) -> Vec<VideoFrame> {
        let mut frames = Vec::new();
        for p in packets {
            frames.extend(dec.decode(p).expect("decode packet"));
        }
        frames.extend(dec.flush().expect("flush"));
        frames
    }

    fn mean_abs_diff(a: &[u8], b: &[u8], high: bool) -> f64 {
        assert_eq!(a.len(), b.len());
        if a.is_empty() {
            return 0.0;
        }
        if high {
            let s: u64 = a
                .chunks_exact(2)
                .zip(b.chunks_exact(2))
                .map(|(x, y)| {
                    (u16::from_le_bytes([x[0], x[1]]) >> 6)
                        .abs_diff(u16::from_le_bytes([y[0], y[1]]) >> 6) as u64
                })
                .sum();
            s as f64 / (a.len() / 2) as f64
        } else {
            let s: u64 = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as u64).sum();
            s as f64 / a.len() as f64
        }
    }

    /// Decode the clip and check it against FFmpeg: frame count, size,
    /// format, increasing PTS, pixel match, non-black content; then reset
    /// and decode again (same output), and decode with a seek floor.
    fn check_clip(clip: &Clip, expect_name: &str, expect_format: PixelFormat) {
        let mut dec = open_software(&clip.track).expect("open software decoder");
        assert_eq!(dec.name(), expect_name);
        let frames = decode_all(dec.as_mut(), &clip.packets);
        assert_eq!(
            frames.len(),
            clip.reference.len(),
            "{expect_name}: frame count vs FFmpeg"
        );
        assert!(frames.len() >= 10, "{expect_name}: too few frames");
        let high = expect_format == PixelFormat::P010;
        for (i, (f, (ry, ruv))) in frames.iter().zip(&clip.reference).enumerate() {
            assert_eq!(
                (f.width, f.height),
                (320, 180),
                "{expect_name} frame {i} size"
            );
            assert_eq!(f.format, expect_format, "{expect_name} frame {i} format");
            assert_eq!(f.y_stride as usize, 320 * if high { 2 } else { 1 });
            let dy = mean_abs_diff(&f.y_plane, ry, high);
            let duv = mean_abs_diff(&f.uv_plane, ruv, high);
            assert!(
                dy < 0.5 && duv < 0.5,
                "{expect_name} frame {i} differs from FFmpeg: Y {dy:.3} UV {duv:.3}"
            );
            let luma_mean = if high {
                f.y_plane
                    .chunks_exact(2)
                    .map(|c| (u16::from_le_bytes([c[0], c[1]]) >> 8) as u64)
                    .sum::<u64>()
                    / (320 * 180)
            } else {
                f.y_plane.iter().map(|&v| v as u64).sum::<u64>() / (320 * 180)
            };
            assert!(
                luma_mean > 30,
                "{expect_name} frame {i} is (nearly) black: mean {luma_mean}"
            );
        }
        for pair in frames.windows(2) {
            assert!(
                pair[1].pts_secs > pair[0].pts_secs,
                "{expect_name}: PTS not increasing: {} then {}",
                pair[0].pts_secs,
                pair[1].pts_secs
            );
        }
        let mut packet_pts: Vec<f64> = clip.packets.iter().map(|p| p.pts_secs).collect();
        packet_pts.sort_by(f64::total_cmp);
        for (f, p) in frames.iter().zip(&packet_pts) {
            assert!(
                (f.pts_secs - p).abs() < 1e-5,
                "{expect_name}: frame PTS {} vs packet PTS {p}",
                f.pts_secs
            );
        }

        // Reset mid-stream, then decode from the start again.
        let half = clip.packets.len() / 2;
        for p in &clip.packets[..half] {
            dec.decode(p).expect("decode before reset");
        }
        dec.reset().expect("reset");
        let again = decode_all(dec.as_mut(), &clip.packets);
        assert_eq!(
            again.len(),
            frames.len(),
            "{expect_name}: frame count after reset"
        );
        assert!(
            again.iter().zip(&frames).all(|(a, b)| a == b),
            "{expect_name}: output after reset differs"
        );

        // Seek floor: pictures before it are dropped, the rest kept.
        dec.reset().expect("reset");
        let floor = packet_pts[packet_pts.len() / 2];
        dec.set_seek_floor(Some(floor));
        let after = decode_all(dec.as_mut(), &clip.packets);
        assert!(!after.is_empty());
        assert!(
            after.iter().all(|f| f.pts_secs >= floor - 0.001),
            "{expect_name}: frame before the seek floor"
        );
        assert_eq!(
            after.len(),
            packet_pts.iter().filter(|&&p| p >= floor - 0.001).count()
        );
    }

    fn live(encoder: &str) -> bool {
        if !have_encoder(encoder) {
            skip(&format!("ffmpeg (or its {encoder} encoder) not found"));
            return false;
        }
        true
    }

    #[test]
    fn live_hevc_8bit() {
        if !live("libx265") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let clip = make_clip(
            &[
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error:bframes=3:keyint=15",
            ],
            "yuv420p",
            1.0,
            &mut files,
        )
        .expect("encode HEVC");
        assert!(
            !clip.track.extra_data.is_empty(),
            "MKV HEVC should carry hvcC"
        );
        check_clip(&clip, "sw-hevc (veylo)", PixelFormat::Nv12);
        check_resume(&clip, open_software(&clip.track).unwrap());
    }

    #[test]
    fn live_hevc_10bit() {
        if !live("libx265") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let Some(clip) = make_clip(
            &[
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error:bframes=3:keyint=15",
            ],
            "yuv420p10le",
            1.0,
            &mut files,
        ) else {
            skip("this ffmpeg's libx265 cannot encode 10-bit");
            return;
        };
        check_clip(&clip, "sw-hevc (veylo)", PixelFormat::P010);
    }

    /// A new MaxCLL in mid-stream belongs to the pictures decoded from
    /// there on, not to the earlier ones still waiting to come out.
    #[test]
    fn live_hevc_hdr_metadata_stays_with_its_picture() {
        if !have_encoder("libx265") {
            skip("no libx265");
            return;
        }
        let mut files = TempFiles(Vec::new());
        let mut clip = make_clip(
            &[
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error:bframes=4:b-adapt=0:keyint=60",
            ],
            "yuv420p",
            1.0,
            &mut files,
        )
        .expect("encode HEVC");
        assert_eq!(clip.track.nal_length_size, 4);
        let mut max_cll_from = |packet: usize, nits: u16| {
            // Prefix SEI, content_light_level_info.
            let mut sei = vec![0x4e, 0x01, 144, 4];
            sei.extend(nits.to_be_bytes());
            sei.extend([0, 100, 0x80]);
            let mut data = (sei.len() as u32).to_be_bytes().to_vec();
            data.extend(sei);
            data.append(&mut clip.packets[packet].data);
            clip.packets[packet].data = data;
        };
        max_cll_from(0, 300);
        max_cll_from(12, 1000);
        let first: Vec<f64> = clip.packets[..12].iter().map(|p| p.pts_secs).collect();

        #[allow(unused_mut)]
        let mut decoders = vec![open_software(&clip.track).expect("open")];
        #[cfg(target_os = "linux")]
        if let Ok(dec) = crate::hwdec::create_video_decoder(&clip.track) {
            decoders.push(dec);
        }
        for dec in &mut decoders {
            let frames = decode_all(dec.as_mut(), &clip.packets);
            assert_eq!(frames.len(), clip.packets.len(), "{}", dec.name());
            for f in &frames {
                let early = first.iter().any(|t| (t - f.pts_secs).abs() < 1e-4);
                assert_eq!(
                    f.hdr_metadata.max_cll,
                    Some(if early { 300 } else { 1000 }),
                    "{} at {:.3} s",
                    dec.name(),
                    f.pts_secs
                );
            }
        }
    }

    #[test]
    fn live_vp9_8bit() {
        if !live("libvpx-vp9") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let clip = make_clip(
            &[
                "-c:v",
                "libvpx-vp9",
                "-deadline",
                "realtime",
                "-cpu-used",
                "8",
                "-g",
                "15",
            ],
            "yuv420p",
            1.0,
            &mut files,
        )
        .expect("encode VP9");
        check_clip(&clip, "sw-vp9 (veylo)", PixelFormat::Nv12);
    }

    #[test]
    fn live_vp9_10bit() {
        if !live("libvpx-vp9") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let Some(clip) = make_clip(
            &[
                "-c:v",
                "libvpx-vp9",
                "-profile:v",
                "2",
                "-deadline",
                "realtime",
                "-cpu-used",
                "8",
                "-g",
                "15",
            ],
            "yuv420p10le",
            1.0,
            &mut files,
        ) else {
            skip("this ffmpeg's libvpx cannot encode 10-bit VP9");
            return;
        };
        check_clip(&clip, "sw-vp9 (veylo)", PixelFormat::P010);
    }

    #[test]
    fn live_av1_8bit() {
        if !live("libaom-av1") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let clip = make_clip(
            &[
                "-c:v",
                "libaom-av1",
                "-cpu-used",
                "8",
                "-usage",
                "realtime",
                "-g",
                "15",
            ],
            "yuv420p",
            1.0,
            &mut files,
        )
        .expect("encode AV1");
        check_clip(&clip, "sw-av1 (veylo)", PixelFormat::Nv12);
    }

    #[test]
    fn live_av1_10bit() {
        if !live("libaom-av1") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let Some(clip) = make_clip(
            &[
                "-c:v",
                "libaom-av1",
                "-cpu-used",
                "8",
                "-usage",
                "realtime",
                "-g",
                "15",
            ],
            "yuv420p10le",
            1.0,
            &mut files,
        ) else {
            skip("this ffmpeg's libaom cannot encode 10-bit AV1");
            return;
        };
        check_clip(&clip, "sw-av1 (veylo)", PixelFormat::P010);
    }

    // ---- seek pre-roll -------------------------------------------------

    /// Decode a clip in full, then again with a seek floor at frame 75
    /// (2.5 s, mid-GOP): access units nothing depends on are dropped before
    /// the floor (`skipped` counts them), and every picture from the floor
    /// on is bit-identical to the full decode, none missing or added.
    fn check_pre_roll<D: VideoDecoder>(
        label: &str,
        codec_args: &[&str],
        pix_fmt: &str,
        open: impl Fn(&VideoTrackInfo) -> Result<D>,
        skipped: impl Fn(&D) -> u32,
        expect_skips: bool,
    ) {
        let mut files = TempFiles(Vec::new());
        let Some(clip) = make_clip(codec_args, pix_fmt, 4.0, &mut files) else {
            skip(&format!("{label}: could not encode the clip"));
            return;
        };
        let mut full_dec = open(&clip.track).expect("open");
        let full = decode_all(&mut full_dec, &clip.packets);
        assert_eq!(full.len(), clip.packets.len(), "{label}: full decode");
        let mut by_pts: Vec<&VideoFrame> = full.iter().collect();
        by_pts.sort_by(|a, b| a.pts_secs.total_cmp(&b.pts_secs));
        for k in [75usize, 40, 100] {
            let target = by_pts[k].pts_secs;
            let mut dec = open(&clip.track).expect("open");
            dec.set_seek_floor(Some(target));
            let mut got = Vec::new();
            for p in &clip.packets {
                got.extend(dec.decode(p).expect("decode"));
            }
            let skips = skipped(&dec);
            got.extend(dec.flush().expect("flush"));
            let want: Vec<&VideoFrame> = full
                .iter()
                .filter(|f| !below_seek_floor(Some(target), f.pts_secs))
                .collect();
            eprintln!(
                "{label}: floor {target:.3} s: {skips} access units not decoded, {} pictures out",
                got.len()
            );
            if expect_skips {
                assert!(skips > 0, "{label}: nothing skipped before {target}");
            } else {
                assert_eq!(skips, 0, "{label}: skipped before {target}");
            }
            assert_eq!(got.len(), want.len(), "{label}: pictures from the floor on");
            for (g, w) in got.iter().zip(&want) {
                assert_eq!(g.pts_secs, w.pts_secs, "{label}: output order");
                assert!(
                    g.y_plane == w.y_plane
                        && g.uv_plane == w.uv_plane
                        && (g.format, g.width, g.height, g.y_stride, g.uv_stride)
                            == (w.format, w.width, w.height, w.y_stride, w.uv_stride),
                    "{label}: picture at {:.3} s differs from the full decode",
                    g.pts_secs
                );
            }
        }
    }

    const X264_PYRAMID: &[&str] = &[
        "-c:v",
        "libx264",
        "-x264-params",
        "bframes=3:b-pyramid=normal:ref=4:keyint=60:min-keyint=60:scenecut=0",
    ];
    const X265_PYRAMID: &[&str] = &[
        "-c:v",
        "libx265",
        "-x265-params",
        "log-level=error:bframes=4:b-pyramid=1:ref=4:keyint=60:min-keyint=60:scenecut=0",
    ];
    const X265_TEMPORAL_LAYERS: &[&str] = &[
        "-c:v",
        "libx265",
        "-x265-params",
        "log-level=error:bframes=4:b-pyramid=1:keyint=60:min-keyint=60:scenecut=0:temporal-layers=3",
    ];

    #[test]
    fn live_pre_roll_our_h264() {
        if !live("libx264") {
            return;
        }
        let open = |t: &VideoTrackInfo| H264Decoder::new(t);
        // (Of the 120 pictures of the clip.)
        let skipped = |d: &H264Decoder| 120 - d.pictures_made();
        check_pre_roll("ours", X264_PYRAMID, "yuv420p", open, skipped, true);
        let fields = [
            "-c:v",
            "libx264",
            "-x264-params",
            "interlaced=1:bframes=3:b-pyramid=normal:ref=4:keyint=60:min-keyint=60:scenecut=0",
        ];
        check_pre_roll("ours, pairs", &fields, "yuv420p", open, skipped, true);
    }

    #[test]
    fn live_pre_roll_our_hevc() {
        if !live("libx265") {
            return;
        }
        let open = |t: &VideoTrackInfo| HevcDecoder::new(t);
        // (Of the 120 pictures of the clip.)
        let skipped = |d: &HevcDecoder| 120 - d.pictures_made();
        for (label, args, pix_fmt) in [
            ("hevc", X265_PYRAMID, "yuv420p"),
            ("hevc in layers", X265_TEMPORAL_LAYERS, "yuv420p"),
            ("hevc of 10 bits", X265_PYRAMID, "yuv420p10le"),
        ] {
            check_pre_roll(label, args, pix_fmt, open, skipped, true);
        }
    }

    /// libaom with alt-refs codes shown frames that refresh no slot.
    const AOM_ARGS: &[&str] = &[
        "-c:v",
        "libaom-av1",
        "-cpu-used",
        "8",
        "-g",
        "60",
        "-lag-in-frames",
        "19",
    ];

    #[test]
    fn live_pre_roll_our_av1() {
        if !live("libaom-av1") {
            return;
        }
        let open = |t: &VideoTrackInfo| Av1Decoder::new(t);
        let skipped = |d: &Av1Decoder| d.skipped;
        check_pre_roll("ours", AOM_ARGS, "yuv420p", open, skipped, true);
    }

    fn x264_args() -> Vec<&'static str> {
        vec!["-c:v", "libx264", "-bf", "2", "-g", "15"]
    }

    fn x265_args() -> Vec<&'static str> {
        vec![
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=error:bframes=3:keyint=15",
        ]
    }

    #[test]
    fn live_h264_8bit() {
        if !live("libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let mut args = x264_args();
        args.extend(["-profile:v", "high"]);
        let clip = make_clip(&args, "yuv420p", 1.0, &mut files).expect("encode H.264");
        check_clip(&clip, "sw-h264 (veylo)", PixelFormat::Nv12);
    }

    /// Whatever a stream makes use of, our pictures are FFmpeg's to the bit.
    #[test]
    fn live_our_h264_is_exact() {
        if !live("libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        for (pix_fmt, params) in [
            (
                "yuv420p",
                "8x8dct=1:bframes=3:b-pyramid=normal:ref=4:weightp=2:direct=spatial:partitions=all",
            ),
            (
                "yuv420p",
                "cabac=0:8x8dct=1:bframes=2:ref=3:direct=temporal:partitions=all:slices=3",
            ),
            (
                "yuv420p",
                "bframes=2:constrained-intra=1:cqm=jvt:deblock=-2,3:chroma-qp-offset=5",
            ),
            (
                "yuv420p",
                "interlaced=1:8x8dct=1:bframes=3:b-pyramid=normal:ref=4:direct=temporal:partitions=all",
            ),
            (
                "yuv420p",
                "interlaced=1:cabac=0:bframes=2:ref=2:direct=spatial:constrained-intra=1",
            ),
            ("yuv420p", "keyint=1:qp=2"),
            ("yuv420p", "crf=45:bframes=8"),
            ("yuv420p10le", "8x8dct=1:bframes=3:ref=4:partitions=all"),
            ("yuv420p10le", "interlaced=1:cabac=0:bframes=2:ref=3"),
        ] {
            let args = ["-c:v", "libx264", "-x264-params", params];
            let Some(clip) = make_clip(&args, pix_fmt, 0.5, &mut files) else {
                skip(&format!("this libx264 does not encode {pix_fmt} {params}"));
                continue;
            };
            let high = pix_fmt.contains("10");
            let format = if high {
                PixelFormat::P010
            } else {
                PixelFormat::Nv12
            };
            check_clip(&clip, "sw-h264 (veylo)", format);
            let mut dec = open_software(&clip.track).unwrap();
            let frames = decode_all(dec.as_mut(), &clip.packets);
            for (i, (frame, (y, uv))) in frames.iter().zip(&clip.reference).enumerate() {
                assert!(
                    *frame.y_plane == y[..] && *frame.uv_plane == uv[..],
                    "{pix_fmt} {params}: picture {i}"
                );
            }
        }
    }

    /// The same with more chroma than films have, and without any loss.
    #[test]
    fn live_our_h264_makes_every_kind_of_chroma() {
        if !live("libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        for (pix_fmt, params) in [
            ("yuv422p", "8x8dct=1:bframes=2:ref=3:weightp=2"),
            ("yuv422p", "cabac=0:interlaced=1:bframes=2"),
            ("yuv422p10le", "8x8dct=1:bframes=2:partitions=all"),
            ("yuv444p", "8x8dct=1:bframes=2:partitions=all"),
            ("yuv444p", "cabac=0:8x8dct=1:interlaced=1"),
            ("yuv444p10le", "8x8dct=1:bframes=2"),
            ("yuv420p", "qp=0:8x8dct=1:bframes=2"),
            ("yuv420p", "qp=0:cabac=0:interlaced=1"),
            ("yuv444p", "qp=0:8x8dct=1"),
        ] {
            let args = ["-c:v", "libx264", "-x264-params", params];
            let Some(clip) = make_clip(&args, pix_fmt, 0.4, &mut files) else {
                skip(&format!("this libx264 does not encode {pix_fmt} {params}"));
                continue;
            };
            let high = pix_fmt.contains("10");
            let format = match high {
                true => PixelFormat::P010,
                false => PixelFormat::Nv12,
            };
            check_clip(&clip, "sw-h264 (veylo)", format);
            let mut dec = open_software(&clip.track).unwrap();
            let frames = decode_all(dec.as_mut(), &clip.packets);
            for (i, (frame, (y, uv))) in frames.iter().zip(&clip.reference).enumerate() {
                let what = format!("{pix_fmt} {params}: picture {i}");
                assert!(
                    *frame.y_plane == y[..] && *frame.uv_plane == uv[..],
                    "{what}"
                );
            }
        }
    }

    /// A stream without a whole picture after the first one: each mends a
    /// part of it. A jump into it shows nothing until all of it is mended,
    /// and what is right from then on.
    #[test]
    fn live_our_h264_begins_where_a_picture_is_mended_bit_by_bit() {
        if !live("libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        // A round is 12 pictures long, of those others are made from.
        for (params, round) in [
            ("intra-refresh=1:keyint=12:bframes=0", 12),
            ("intra-refresh=1:keyint=12:bframes=2", 36),
        ] {
            let args = ["-c:v", "libx264", "-x264-params", params];
            let clip = make_clip(&args, "yuv420p", 2.0, &mut files).expect("encode H.264");
            let mut dec = H264Decoder::new(&clip.track).unwrap();
            let full = decode_all(&mut dec, &clip.packets);
            assert_eq!(full.len(), clip.packets.len());
            let mut shown = 0;
            for from in 1..clip.packets.len() - 2 * round.min(12) {
                dec.reset().unwrap();
                let after = decode_all(&mut dec, &clip.packets[from..]);
                for frame in &after {
                    let whole = full.iter().find(|f| f.pts_secs == frame.pts_secs);
                    assert!(whole == Some(frame), "{params}: {} s", frame.pts_secs);
                }
                // (The next round begins within one of them.)
                let waited = full.len() - from - after.len();
                assert!(waited <= 2 * round, "{params} from {from}: {waited}");
                shown += after.len();
            }
            assert!(shown > 100, "{params}: {shown}");
        }
    }

    /// The test picture inside a larger one whose border the stream hides:
    /// it comes out alone, without the hidden columns on its left.
    #[test]
    fn live_h264_cropped_on_the_left() {
        if !live("libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let mut args = x264_args();
        args.extend([
            "-vf",
            "pad=336:192:2:4:red",
            "-bsf:v",
            "h264_metadata=crop_left=2:crop_right=14:crop_top=4:crop_bottom=8",
        ]);
        let clip = make_clip(&args, "yuv420p", 1.0, &mut files).expect("encode H.264");
        check_clip(&clip, "sw-h264 (veylo)", PixelFormat::Nv12);
    }

    /// A stream that does not say how far its pictures are reordered: the
    /// first ones are not lost while the decoder finds out.
    #[test]
    fn live_h264_unsaid_reordering_loses_no_picture() {
        /// A Main profile SPS (progressive, POC type 0) without its VUI.
        fn without_vui(nal: &[u8]) -> Vec<u8> {
            let rbsp = bitstream::rbsp_from_ebsp(&nal[1..]);
            let mut r = bitstream::BitReader::new(&rbsp);
            r.skip_bits(24).unwrap(); // profile, constraints, level
            r.read_ue().unwrap(); // seq_parameter_set_id
            r.read_ue().unwrap(); // log2_max_frame_num_minus4
            assert_eq!(r.read_ue().unwrap(), 0, "pic_order_cnt_type");
            r.read_ue().unwrap(); // log2_max_pic_order_cnt_lsb_minus4
            r.read_ue().unwrap(); // max_num_ref_frames
            r.read_flag().unwrap(); // gaps_in_frame_num_value_allowed_flag
            r.read_ue().unwrap(); // pic_width_in_mbs_minus1
            r.read_ue().unwrap(); // pic_height_in_map_units_minus1
            assert!(r.read_flag().unwrap(), "frame_mbs_only_flag");
            r.read_flag().unwrap(); // direct_8x8_inference_flag
            if r.read_flag().unwrap() {
                for _ in 0..4 {
                    r.read_ue().unwrap(); // frame_crop_*_offset
                }
            }
            let mut w = bitstream::BitWriter::default();
            w.copy(&mut bitstream::BitReader::new(&rbsp), r.position())
                .unwrap();
            assert!(r.read_flag().unwrap(), "x264 writes a VUI");
            w.bit(false); // vui_parameters_present_flag
            w.bit(true); // rbsp_stop_one_bit
            let mut out = vec![nal[0]];
            bitstream::ebsp_from_rbsp(&w.into_bytes(), &mut out);
            out
        }

        if !live("libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        // B pictures that others refer to: two pictures wait at a time.
        let args = [
            "-c:v",
            "libx264",
            "-profile:v",
            "main",
            "-x264-params",
            "keyint=16:bframes=3:b-adapt=0:b-pyramid=normal",
        ];
        let mut clip = make_clip(&args, "yuv420p", 1.0, &mut files).expect("encode H.264");
        let cfg = bitstream::AvccConfig::parse(&clip.track.extra_data).unwrap();
        let mut avcc = clip.track.extra_data[..5].to_vec();
        for (count, nals) in [
            (0xe0, vec![without_vui(&cfg.sps[0])]),
            (0x00, vec![cfg.pps[0].clone()]),
        ] {
            avcc.push(count | nals.len() as u8);
            for nal in nals {
                avcc.extend_from_slice(&(nal.len() as u16).to_be_bytes());
                avcc.extend_from_slice(&nal);
            }
        }
        clip.track.extra_data = avcc;
        check_clip(&clip, "sw-h264 (veylo)", PixelFormat::Nv12);
    }

    #[test]
    fn live_h264_10bit() {
        if !live("libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let mut args = x264_args();
        args.extend(["-profile:v", "high10"]);
        let Some(clip) = make_clip(&args, "yuv420p10le", 1.0, &mut files) else {
            skip("this ffmpeg's libx264 cannot encode 10-bit");
            return;
        };
        check_clip(&clip, "sw-h264 (veylo)", PixelFormat::P010);
    }

    /// Raw Annex B packets with no configuration record (an MPEG-TS style
    /// track): parameter sets arrive in-band.
    #[test]
    fn live_hevc_annexb_without_hvcc() {
        if !live("libx265") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let mut clip = make_clip(&x265_args(), "yuv420p", 1.0, &mut files).expect("encode HEVC");
        let cfg = bitstream::hevc::HvccConfig::parse(&clip.track.extra_data).unwrap();
        let mut ps = Vec::new();
        for nal in cfg.parameter_sets() {
            ps.extend_from_slice(&[0, 0, 0, 1]);
            ps.extend_from_slice(&nal);
        }
        for p in &mut clip.packets {
            let nals = bitstream::split_avcc_nals(&p.data, cfg.nal_length_size).unwrap();
            let mut annexb = if p.is_keyframe {
                ps.clone()
            } else {
                Vec::new()
            };
            for nal in nals {
                annexb.extend_from_slice(&[0, 0, 0, 1]);
                annexb.extend_from_slice(nal);
            }
            p.data = annexb;
        }
        clip.track.extra_data.clear();
        clip.track.nal_length_size = 0;
        check_clip(&clip, "sw-hevc (veylo)", PixelFormat::Nv12);
    }

    /// MPEG-2 says its shape in the stream, and a transport stream nowhere
    /// else: 16:9 on 720x576 must not come out thin.
    #[test]
    fn the_shape_of_mpeg2_pictures_comes_with_them() {
        if !live("mpeg2video") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        for (size, aspect, want) in [("720x576", "16:9", (64, 45)), ("720x576", "4:3", (16, 15))] {
            let ts = temp_path(&mut files, "ts");
            assert!(run(Command::new("ffmpeg")
                .args([
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i"
                ])
                .arg(format!("testsrc=size={size}:rate=25"))
                .args(["-t", "0.4", "-c:v", "mpeg2video", "-aspect", aspect])
                .arg(&ts)));
            let (packets, track) = demux_video(&ts);
            let mut dec = open_software(&track).expect("open MPEG-2");
            let frames = decode_all(dec.as_mut(), &packets);
            assert!(!frames.is_empty());
            assert!(
                frames.iter().all(|f| f.sar == want),
                "{aspect}: {:?}",
                frames[0].sar
            );
        }
    }

    /// The headers of a VC-1 stream.
    const VC1_HEADERS: [u8; 41] = [
        0, 0, 1, 0x0f, 0xdb, 0xfe, 0x3b, 0xf2, 0x1b, 0xca, 0x3b, 0xf8, 0x86, 0xf1, 0x80, 0xca,
        0x02, 0x02, 0x03, 0x09, 0xa5, 0xb8, 0xd7, 0x07, 0xfc, 0, 0, 1, 0x0e, 0x5a, 0xc7, 0xfc,
        0xef, 0xc8, 0x6c, 0x40, 0, 0, 1, 0x0d, 0x11,
    ];

    #[test]
    fn vc1_opens_with_the_headers_of_its_container_or_first_packet() {
        let codec = VideoCodec::Unknown("vc1".into());
        let headers = &VC1_HEADERS[..36];
        // Matroska (after its reader took the BITMAPINFOHEADER off), MP4
        // (seven bytes of the box before them), a transport stream (none).
        for extra in [
            headers.to_vec(),
            [&[0xc0, 0, 0, 0, 0, 0, 0][..], headers].concat(),
            vec![],
        ] {
            let mut track = test_track(codec.clone());
            track.extra_data = extra;
            let mut dec = open_software(&track).unwrap();
            assert_eq!(dec.name(), "sw-vc1 (veylo)");
            assert!(dec.flush().unwrap().is_empty());
            dec.reset().unwrap();
        }
        // Headers no decoder can use are an error when it opens.
        let mut track = test_track(codec);
        track.extra_data = [&[0, 0, 1, 0x0f][..], &[0; 8], &[0, 0, 1, 0x0e, 0]].concat();
        assert!(open_software(&track).is_err());
    }

    /// `VEYLO_VC1_SAMPLES`: a folder with VC-1 streams (FFmpeg's test suite
    /// has some). Each is put into Matroska and a transport stream and must
    /// come out as FFmpeg decodes it.
    #[test]
    #[ignore = "needs VC-1 samples"]
    fn vc1_samples_decode_like_ffmpeg() {
        let folder = std::env::var("VEYLO_VC1_SAMPLES").expect("VEYLO_VC1_SAMPLES");
        for sample in std::fs::read_dir(folder).unwrap().flatten() {
            let mut files = TempFiles(Vec::new());
            let ffmpeg = || {
                let mut c = Command::new("ffmpeg");
                c.args(["-hide_banner", "-loglevel", "error", "-y", "-i"]);
                c
            };
            for container in ["mkv", "ts"] {
                let (film, raw) = (
                    temp_path(&mut files, container),
                    temp_path(&mut files, "yuv"),
                );
                assert!(run(ffmpeg()
                    .arg(sample.path())
                    .args(["-c", "copy"])
                    .arg(&film)));
                assert!(run(ffmpeg()
                    .arg(&film)
                    .args([
                        "-fps_mode",
                        "passthrough",
                        "-pix_fmt",
                        "nv12",
                        "-f",
                        "rawvideo"
                    ])
                    .arg(&raw)));
                let (packets, track) = demux_video(&film);
                assert_eq!(track.codec, VideoCodec::Unknown("vc1".into()));
                let mut dec = open_software(&track).expect("open VC-1");
                let mut frames = Vec::new();
                for p in &packets {
                    frames.extend(dec.decode(p).unwrap_or_default());
                }
                frames.extend(dec.flush().unwrap());
                let (w, h) = (frames[0].width as usize, frames[0].height as usize);
                let reference = std::fs::read(&raw).unwrap();
                let want: Vec<&[u8]> = reference.chunks_exact(w * h * 3 / 2).collect();
                let same = frames
                    .iter()
                    .zip(&want)
                    .filter(|(f, r)| f.y_plane == r[..w * h] && f.uv_plane == r[w * h..])
                    .count();
                eprintln!(
                    "{:?} in {container}: {} pictures of {}, {same} the same",
                    sample.file_name(),
                    frames.len(),
                    want.len()
                );
                assert_eq!((frames.len(), same), (want.len(), want.len()));
            }
        }
    }

    /// Some Matroska files have Annex B parameter sets where the `avcC` or
    /// `hvcC` record belongs, and packets like them.
    #[test]
    fn live_annexb_parameter_sets_in_place_of_the_record() {
        for (args, name) in [
            (x264_args(), "sw-h264 (veylo)"),
            (x265_args(), "sw-hevc (veylo)"),
        ] {
            let mut files = TempFiles(Vec::new());
            let Some(mut clip) = make_clip(&args, "yuv420p", 0.5, &mut files) else {
                skip("no encoder");
                continue;
            };
            clip.track.extra_data = bitstream::TrackUnits::of(&clip.track)
                .unwrap()
                .annexb(|_| true);
            clip.track.nal_length_size = 0;
            for p in &mut clip.packets {
                p.data = bitstream::avcc_to_annexb(&p.data, 4).unwrap();
            }
            check_clip(&clip, name, PixelFormat::Nv12);
        }
    }

    #[test]
    fn live_hevc_dolby_vision_5_is_tagged_ipt() {
        if !live("libx265") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let mut clip = make_clip(&x265_args(), "yuv420p", 0.4, &mut files).expect("encode HEVC");
        clip.track.dolby_vision_profile = Some(5);
        let mut dec = open_software(&clip.track).expect("open");
        let frames = decode_all(dec.as_mut(), &clip.packets);
        assert!(!frames.is_empty());
        assert!(frames
            .iter()
            .all(|f| f.color_space == ColorSpace::DolbyVisionIpt
                && f.transfer == TransferFunction::Pq
                && f.color_range == ColorRange::Full));
    }

    /// A seek: reset mid-stream, then decode from a later keyframe on.
    #[test]
    fn live_h264_reset_and_resume_at_a_keyframe() {
        if !live("libx264") {
            return;
        }
        let mut files = TempFiles(Vec::new());
        let clip = make_clip(&x264_args(), "yuv420p", 2.0, &mut files).expect("encode H.264");
        check_resume(&clip, open_software(&clip.track).unwrap());
    }

    fn check_resume(clip: &Clip, mut dec: Box<dyn VideoDecoder>) {
        let full = decode_all(dec.as_mut(), &clip.packets);
        let key = clip
            .packets
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, p)| p.is_keyframe)
            .map(|(i, _)| i)
            .expect("a second keyframe");
        for p in &clip.packets[..key + 3] {
            dec.decode(p).unwrap();
        }
        dec.reset().unwrap();
        let resumed = decode_all(dec.as_mut(), &clip.packets[key..]);
        let key_pts = clip.packets[key].pts_secs;
        let expected: Vec<&VideoFrame> = full
            .iter()
            .filter(|f| f.pts_secs >= key_pts - 1e-6)
            .collect();
        assert_eq!(resumed.len(), expected.len(), "frames after the keyframe");
        assert!(resumed.iter().zip(&expected).all(|(a, b)| a == *b));
        assert!(resumed.windows(2).all(|w| w[1].pts_secs > w[0].pts_secs));
    }

    fn encode_and_decode_legacy(
        encoder: &str,
        ext: &str,
        codec_args: &[&str],
        want_codec: &str,
        want_decoder: &str,
    ) {
        if !have_encoder(encoder) {
            skip(&format!("no {encoder}"));
            return;
        }
        let mut files = TempFiles(Vec::new());
        let path = temp_path(&mut files, ext);
        let ok = run(Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x120:rate=25",
                "-frames:v",
                "8",
                "-pix_fmt",
                "yuv420p",
                "-c:v",
                encoder,
            ])
            .args(codec_args)
            .arg(&path));
        assert!(ok, "ffmpeg failed to encode {encoder} .{ext}");
        let (packets, track) = demux_video(&path);
        assert!(
            !packets.is_empty(),
            "no video packets demuxed from {encoder} .{ext}"
        );
        assert_eq!(track.codec, VideoCodec::Unknown(want_codec.into()));
        let mut dec = match open_software(&track) {
            Ok(dec) => dec,
            Err(PlayerError::UnsupportedCodec(e)) => {
                skip(&e);
                return;
            }
            Err(e) => panic!("open_software failed for {want_codec}: {e}"),
        };
        assert_eq!(dec.name(), want_decoder);
        let frames = decode_all(dec.as_mut(), &packets);
        assert!(
            !frames.is_empty(),
            "decoded 0 frames for {encoder} .{ext} via {want_decoder}"
        );
        assert_eq!((frames[0].width, frames[0].height), (160, 120));
        assert_eq!(frames[0].format, PixelFormat::Nv12);
    }

    #[test]
    fn live_legacy_mpeg2_ts_and_mkv() {
        encode_and_decode_legacy(
            "mpeg2video",
            "ts",
            &["-bf", "0"],
            "mpeg2",
            "sw-mpeg2 (veylo)",
        );
        encode_and_decode_legacy(
            "mpeg2video",
            "mkv",
            &["-bf", "0"],
            "mpeg2",
            "sw-mpeg2 (veylo)",
        );
    }

    #[test]
    fn live_legacy_mpeg4_mp4() {
        encode_and_decode_legacy("mpeg4", "mp4", &["-bf", "0"], "mpeg4", "sw-mpeg4 (veylo)");
    }

    #[test]
    fn live_legacy_vp8_webm() {
        encode_and_decode_legacy(
            "libvpx",
            "webm",
            &["-b:v", "200k", "-deadline", "realtime"],
            "vp8",
            "sw-vp8 (veylo)",
        );
    }

    /// Decode speed of a synthetic 4K HEVC clip through `open_software`
    /// (`cargo test --release -- --ignored hevc_4k --nocapture`).
    /// `VEYLO_BENCH_BITS=10` encodes 10-bit; `VEYLO_BENCH_SECS` the length.
    #[test]
    #[ignore]
    fn live_hevc_4k_decode_fps() {
        if !have_encoder("libx265") {
            skip("no libx265");
            return;
        }
        let ten = std::env::var("VEYLO_BENCH_BITS").as_deref() == Ok("10");
        let secs: f32 = std::env::var("VEYLO_BENCH_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(4.0);
        let mut files = TempFiles(Vec::new());
        let mkv = temp_path(&mut files, "mkv");
        assert!(run(Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i"
            ])
            // Film-like grain keeps the bitrate realistic (testsrc2 alone
            // is nearly free to decode).
            .arg("testsrc2=size=3840x2160:rate=24,noise=alls=8:allf=t")
            .args(["-t", &secs.to_string()])
            .args(["-pix_fmt", if ten { "yuv420p10le" } else { "yuv420p" }])
            .args([
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-b:v",
                "25M",
                // No WPP: only frame threading can spread the work.
                "-x265-params",
                "log-level=error:keyint=48:bframes=3:wpp=0",
            ])
            .arg(&mkv)));
        let want = if ten { "yuv420p10le" } else { "yuv420p" };
        if encoded_pix_fmt(&mkv).as_deref() != Some(want) {
            skip("this ffmpeg's libx265 cannot encode the requested depth");
            return;
        }
        let (packets, track) = demux_video(&mkv);
        let bytes: usize = packets.iter().map(|p| p.data.len()).sum();
        eprintln!(
            "clip: {} frames, {:.1} Mbit/s",
            packets.len(),
            bytes as f64 * 8.0 / secs as f64 / 1e6
        );
        let mut dec = open_software(&track).expect("open");
        let t = std::time::Instant::now();
        let frames = decode_all(dec.as_mut(), &packets);
        let dt = t.elapsed().as_secs_f64();
        assert_eq!(frames.len(), packets.len());
        assert_eq!((frames[0].width, frames[0].height), (3840, 2160));
        eprintln!(
            "4K HEVC {}-bit via [{}]: {} frames in {dt:.2}s = {:.1} fps",
            if ten { 10 } else { 8 },
            dec.name(),
            frames.len(),
            frames.len() as f64 / dt
        );
    }
}
