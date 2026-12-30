//! Pictures of the film to choose from, beside the film: its key pictures, small.
//!
//! A key picture is made of itself alone. Our own decoders here make only those, on the
//! processor, so the frames to choose from come the same way on every system and never take the
//! hardware decoder from the film.

mod av1;
mod h264;
mod hevc;
mod mpeg;
mod shelf;
mod small;
mod vp8;
mod vp9;

use std::sync::Arc;

use crate::bitstream::dovi_rpu::{find_rpu_nal, RpuParser};
use crate::bitstream::{packet_nals, ColorSignal, PictureColor, TrackUnits};
use crate::swdec::mpeg2::{self, is_mpeg2};
use crate::swdec::mpeg4::{self, is_mpeg4};
use crate::swdec::vc1::{self, is_vc1};
use crate::swdec::vp8::is_vp8;
use crate::{ColorSpace, PlayerError, Result, VideoCodec, VideoFrame, VideoTrackInfo};
pub use shelf::{step_back, Pack, Soon, StillSource, Stills, Wish};

/// More samples than any film has (8192 x 4352), and no side longer than this.
const MOST: u32 = 8192 * 4352;
const MOST_SIDE: u32 = 16_384;

/// A key picture as its stream has it.
pub struct Yuv {
    pub width: usize,
    pub height: usize,
    /// The part that is shown: left, top, width, height.
    pub crop: [usize; 4],
    /// Bits to a sample.
    pub depth: u32,
    pub chroma_depth: u32,
    /// Luma, and the two chroma planes at half its size.
    pub planes: [Vec<u16>; 3],
    pub stride: [usize; 3],
    pub color: ColorSignal,
}

/// Makes the key pictures of one stream.
pub struct KeyPictures {
    how: How,
    track: VideoTrackInfo,
    dovi: RpuParser,
}
enum How {
    H264(h264::H264),
    Hevc(hevc::Hevc),
    /// (Its pictures say all of themselves, and so do those of the next.)
    Vp8,
    Vp9,
    /// (What the container has of it goes with every picture, and so with those of the next.)
    Av1,
    Mpeg2,
    Mpeg4,
    Vc1,
}
impl KeyPictures {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        // (A record that cannot be read: the pictures bring their own sets.)
        let units = TrackUnits::of(track).unwrap_or_default();
        let how = match &track.codec {
            VideoCodec::H264 => How::H264(h264::H264::new(&units.units())),
            VideoCodec::Hevc => How::Hevc(hevc::Hevc::new(&units.units())),
            VideoCodec::Vp9 => How::Vp9,
            VideoCodec::Av1 => How::Av1,
            codec if is_vp8(codec) => How::Vp8,
            codec if is_mpeg2(codec) => How::Mpeg2,
            codec if is_mpeg4(codec) => How::Mpeg4,
            codec if is_vc1(codec) => How::Vc1,
            other => {
                return Err(PlayerError::UnsupportedCodec(format!(
                    "no stills of {other:?}"
                )))
            }
        };
        Ok(Self {
            how,
            track: track.clone(),
            dovi: RpuParser::new(),
        })
    }
    /// Whether what the container says of the stream lets us make its pictures.
    pub fn possible(&self) -> bool {
        match &self.how {
            How::H264(d) => d.possible(),
            How::Hevc(d) => d.possible(),
            How::Vp8 | How::Vp9 | How::Av1 | How::Mpeg2 | How::Mpeg4 | How::Vc1 => true,
        }
    }
    /// The key picture in a packet at about `width` columns, with the colours of the film's own.
    pub fn small(&mut self, packet: &[u8], width: usize) -> Result<VideoFrame> {
        let yuv = self.decode(packet)?;
        let guess = if yuv.crop[3] <= 576 {
            ColorSpace::Bt601
        } else {
            ColorSpace::Bt709
        };
        let signal = yuv.color.or(&ColorSignal::from_track(&self.track));
        let mut color: PictureColor = signal.resolve(guess);
        let mut dovi = None;
        if self.track.dolby_vision_ipt() {
            // Whatever the stream says of itself.
            color = color.dolby_vision_ipt();
            let rpu = find_rpu_nal(packet, self.track.nal_length_size);
            let rpu = rpu.and_then(|nal| self.dovi.parse(nal).ok());
            dovi = rpu.map(|rpu| Arc::new(rpu.reshape()));
        }
        small::small(&yuv, width, color, dovi)
            .ok_or_else(|| PlayerError::UnsupportedCodec("a still of nearly nothing".into()))
    }
    /// The key picture in a packet.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Yuv> {
        let nals = || packet_nals(packet, self.track.nal_length_size);
        let size = [self.track.width as usize, self.track.height as usize];
        let config = &self.track.extra_data;
        match &mut self.how {
            How::H264(d) => d.decode(&nals()?),
            How::Hevc(d) => d.decode(&nals()?),
            How::Vp8 => vp8::decode(packet),
            How::Vp9 => vp9::decode(packet),
            How::Av1 => av1::decode(config, packet),
            How::Mpeg2 => mpeg::yuv(mpeg2::key::key_picture(config, packet)),
            How::Mpeg4 => mpeg::yuv(mpeg4::key::key_picture(config, size, packet)),
            How::Vc1 => {
                let codec = &self.track.codec;
                mpeg::yuv(vc1::key::key_picture(codec, config, size, packet))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demux::test_util::ffmpeg_sample;
    use crate::TrackKind;

    /// Whatever a damaged file holds, a picture comes out or an error, never a panic.
    #[test]
    fn damaged_pictures_end_in_an_error_at_worst() {
        let busy = "testsrc2=s=176x144:r=2:d=2,noise=alls=30:allf=t";
        let hevc = "log-level=none:keyint=1:tskip=1:pcm=1:slices=2:scaling-list=default";
        let tries: u32 = std::env::var("VEYLO_DAMAGED").map_or(60, |n| n.parse().unwrap());
        // xorshift: the same damage every time.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut random = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below.max(1) as u64) as usize
        };
        for (name, codec) in [
            (
                "cabac.mkv",
                &["libx264", "-x264-params", "keyint=1:slices=2"][..],
            ),
            (
                "cavlc.mkv",
                &["libx264", "-x264-params", "keyint=1:cabac=0:cqm=jvt"],
            ),
            ("fine.mkv", &["libx264", "-x264-params", "keyint=1:qp=1"]),
            ("h265.mkv", &["libx265", "-crf", "12", "-x265-params", hevc]),
            (
                "tiles.mkv",
                &[
                    "libx265",
                    "-crf",
                    "30",
                    "-x265-params",
                    "log-level=none:keyint=1",
                ],
            ),
            (
                "vp9.mkv",
                &[
                    "libvpx-vp9",
                    "-g",
                    "1",
                    "-deadline",
                    "realtime",
                    "-crf",
                    "12",
                ],
            ),
            (
                "av1.mkv",
                &["libaom-av1", "-g", "1", "-cpu-used", "8", "-crf", "20"],
            ),
            (
                "vp8.mkv",
                &["libvpx", "-g", "1", "-b:v", "2M", "-slices", "4"],
            ),
            // (These know few rates.)
            (
                "mpeg2.mkv",
                &["mpeg2video", "-r", "25", "-frames:v", "4", "-g", "1"],
            ),
            (
                "mpeg1.mkv",
                &["mpeg1video", "-r", "25", "-frames:v", "4", "-g", "1"],
            ),
            ("mpeg4.mkv", &["mpeg4", "-g", "1", "-qscale:v", "4"]),
        ] {
            let mut args = vec!["-f", "lavfi", "-i", busy, "-pix_fmt", "yuv420p", "-c:v"];
            args.extend(codec);
            let Some(path) = ffmpeg_sample(name, &args) else {
                continue;
            };
            let mut demuxer = crate::demux::open_file(&path).unwrap();
            let track = demuxer.info().video.clone().unwrap();
            let mut whole = KeyPictures::new(&track).unwrap();
            while let Some(p) = demuxer.next_packet().unwrap() {
                assert_eq!(p.kind, TrackKind::Video);
                let good = whole.small(&p.data, 88).unwrap();
                assert_eq!((good.width, good.height), (88, 72), "{name}");
                for _ in 0..tries {
                    let mut data = p.data.clone();
                    let mut track = track.clone();
                    for _ in 0..1 + random(4) {
                        // The start says how the rest is read: hit it more often.
                        let reach = [data.len(), 64][random(2)];
                        let at = random(reach.min(data.len()));
                        match random(4) {
                            0 => data[at] = random(256) as u8,
                            1 => data[at] ^= 1 << random(8),
                            2 => data.truncate(at + 1),
                            _ => {
                                // (VP8 and VP9 have none.)
                                let at = random(track.extra_data.len());
                                if let Some(byte) = track.extra_data.get_mut(at) {
                                    *byte ^= 1 << random(8);
                                }
                            }
                        }
                    }
                    if let Ok(mut damaged) = KeyPictures::new(&track) {
                        let _ = damaged.small(&data, 88);
                    }
                }
            }
        }
    }
}
