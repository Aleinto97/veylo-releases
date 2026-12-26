//! Pictures of the film to choose from, beside the film: its key pictures, small.
//!
//! A key picture is made of itself alone. Our own decoders here make only those, on the
//! processor, so the frames to choose from come the same way on every system and never take the
//! hardware decoder from the film.

mod cabac;
mod h264;
mod hevc;
mod shelf;
mod small;

use std::sync::Arc;

use crate::bitstream::dovi_rpu::{find_rpu_nal, RpuParser};
use crate::bitstream::{split_annexb_nals, split_avcc_nals, ColorSignal, PictureColor};
use crate::{
    ColorRange, ColorSpace, PlayerError, Result, TransferFunction, VideoCodec, VideoFrame,
    VideoTrackInfo,
};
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
}
impl KeyPictures {
    pub fn new(track: &VideoTrackInfo) -> Result<Self> {
        let how = match &track.codec {
            VideoCodec::H264 => How::H264(h264::H264::new(&track.extra_data)),
            VideoCodec::Hevc => How::Hevc(hevc::Hevc::new(&track.extra_data)),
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
        if self.track.dolby_vision_profile == Some(5) {
            // Whatever the stream says of itself.
            color = PictureColor {
                color_space: ColorSpace::DolbyVisionIpt,
                transfer: TransferFunction::Pq,
                color_range: ColorRange::Full,
                ..color
            };
            let rpu = find_rpu_nal(packet, self.track.nal_length_size);
            let rpu = rpu.and_then(|nal| self.dovi.parse(nal).ok());
            dovi = rpu.map(|rpu| Arc::new(rpu.reshape()));
        }
        Ok(small::small(&yuv, width, color, dovi))
    }
    /// The key picture in a packet.
    pub fn decode(&mut self, packet: &[u8]) -> Result<Yuv> {
        let nals = match self.track.nal_length_size {
            0 => split_annexb_nals(packet),
            size => split_avcc_nals(packet, size)?,
        };
        match &mut self.how {
            How::H264(d) => d.decode(&nals),
            How::Hevc(d) => d.decode(&nals),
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
                                let at = random(track.extra_data.len());
                                track.extra_data[at] ^= 1 << random(8);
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
