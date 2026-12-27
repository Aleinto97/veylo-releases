//! What the Windows decoder (`mf.rs`) goes by, without a type of the system's: what a stream asks
//! of a decoder and what a graphics chip takes. Tested on every host.

use crate::bitstream::{h264, hevc};
use crate::decoders::{CodecDecode, MaxPicture};
use crate::VideoCodec;

/// What a sequence parameter set says a decoder must be able to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sequence {
    pub bit_depth: u32,
    /// `chroma_format_idc`: 1 is 4:2:0.
    pub chroma: u32,
    /// Pictures the decoder keeps to refer to, at most.
    pub references: u32,
}

impl Sequence {
    /// Of an H.264 or HEVC unit (with its header), when it is a sequence parameter set.
    pub fn of(codec: &VideoCodec, nal: &[u8]) -> Option<Self> {
        match codec {
            VideoCodec::H264 => {
                let nal = h264::ParsedNal::new(nal).ok()?;
                let sps = (nal.header.nal_unit_type == h264::NAL_SPS).then_some(&nal.rbsp)?;
                let sps = h264::Sps::parse(sps).ok()?;
                Some(Self {
                    bit_depth: 8 + sps.bit_depth_luma_minus8.max(sps.bit_depth_chroma_minus8),
                    chroma: sps.chroma_format_idc,
                    references: sps.dpb_frames() as u32,
                })
            }
            VideoCodec::Hevc => {
                let nal = hevc::ParsedNal::new(nal).ok()?;
                let sps = (nal.header.nal_unit_type == hevc::NAL_SPS).then_some(&nal.rbsp)?;
                let sps = hevc::Sps::parse(sps).ok()?;
                Some(Self {
                    bit_depth: sps.bit_depth_luma().max(sps.bit_depth_chroma()),
                    chroma: sps.chroma_format_idc,
                    references: sps.max_dec_pic_buffering() as u32,
                })
            }
            _ => None,
        }
    }

    /// Why no decoder of Windows' takes such a stream. (They open for it all the same, offer no
    /// output that fits once its first picture is in, and some never return from the call after.)
    pub fn refusal(&self, codec: &VideoCodec) -> Option<String> {
        let (name, most) = match codec {
            VideoCodec::H264 => ("H.264", 8),
            _ => ("HEVC", 10),
        };
        let chroma = match self.chroma {
            2 => "4:2:2",
            3 => "4:4:4",
            _ if self.bit_depth > most => "4:2:0",
            _ => return None,
        };
        let depth = self.bit_depth;
        Some(format!(
            "Windows has no decoder for {name} {chroma} in {depth} bits"
        ))
    }
}

/// How many of its textures a decoder can spare for the display: of a `pool`, what the stream's
/// `references` and the picture being decoded leave, and no more than was `asked` for. (0 or 1:
/// the decoder makes its textures one by one, as many as it needs.)
pub(crate) fn spare_textures(pool: u32, references: u32, asked: usize) -> usize {
    match pool {
        0 | 1 => asked,
        _ => asked.min(pool.saturating_sub(references + 1) as usize),
    }
}

/// Picture sizes a graphics chip is asked about, the largest first: 8K, 4K, 1080p.
pub(crate) const SIZES: [(u32, u32); 3] = [(7680, 4320), (3840, 2160), (1920, 1088)];

/// The largest of [`SIZES`] that `takes` says yes to.
pub(crate) fn largest(takes: impl Fn(u32, u32) -> bool) -> Option<MaxPicture> {
    let found = SIZES.into_iter().find(|&(w, h)| takes(w, h))?;
    Some(match found {
        // (Films for cinemas are a little wider than 4K.)
        (3840, 2160) => MaxPicture::new(4096, 2304),
        (w, h) => MaxPicture::new(w, h),
    })
}

/// How a codec is decoded that Windows has a decoder for: by the graphics chip as far as that
/// reaches (`gpu`: 8 and 10 bits), else by the same decoder on the processor, up to `processor`.
pub(crate) fn of_codec(
    installed: bool,
    gpu: [Option<MaxPicture>; 2],
    ten_bit: bool,
    processor: MaxPicture,
) -> CodecDecode {
    if !installed {
        return CodecDecode::default();
    }
    CodecDecode {
        hardware: gpu[0],
        hardware_10bit: gpu[1].filter(|_| ten_bit),
        software: Some(processor),
        software_10bit: ten_bit.then_some(processor),
    }
}

/// How long after the graphics driver went away a device without one is refused: a driver that is
/// being replaced is back within seconds, and a film would stay on the processor for good.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const DRIVER_COMES_BACK: std::time::Duration = std::time::Duration::from_secs(10);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decoders::DecodePath;

    fn sequence(bit_depth: u32, chroma: u32) -> Sequence {
        Sequence {
            bit_depth,
            chroma,
            references: 4,
        }
    }

    #[test]
    fn what_windows_cannot_decode_is_known_before_it_is_asked() {
        let (avc, hevc) = (VideoCodec::H264, VideoCodec::Hevc);
        for (codec, bits, chroma, refused) in [
            (&avc, 8, 1, false),
            (&avc, 10, 1, true),
            (&hevc, 8, 1, false),
            (&hevc, 10, 1, false),
            (&hevc, 12, 1, true),
            (&hevc, 10, 2, true),
            (&hevc, 8, 3, true),
        ] {
            let why = sequence(bits, chroma).refusal(codec);
            assert_eq!(why.is_some(), refused, "{codec:?} {bits} {chroma}: {why:?}");
        }
        let why = sequence(10, 2).refusal(&hevc).unwrap();
        assert_eq!(why, "Windows has no decoder for HEVC 4:2:2 in 10 bits");
    }

    #[test]
    fn a_decoder_keeps_what_its_stream_needs() {
        assert_eq!(spare_textures(23, 16, 6), 6);
        // A decoder that did not make the extra ones it was asked for.
        assert_eq!(spare_textures(9, 4, 6), 4);
        assert_eq!(spare_textures(5, 8, 6), 0);
        assert_eq!(spare_textures(1, 4, 6), 6);
    }

    #[test]
    fn only_what_the_graphics_chip_takes_counts_as_hardware() {
        let on_cpu = MaxPicture::new(2560, 1440);
        // An AV1 decoder from the store on a chip without AV1.
        let av1 = of_codec(true, [None, None], true, on_cpu);
        assert_eq!(av1.path(true, 3840, 2160), DecodePath::Unsupported);
        assert_eq!(av1.path(true, 1920, 1080), DecodePath::Software);
        // HEVC in 8 bits up to 4K, in 10 not at all.
        let four_k = largest(|w, _| w <= 3840);
        let hevc = of_codec(true, [four_k, None], true, MaxPicture::ANY);
        assert_eq!(hevc.path(false, 4096, 2160), DecodePath::Hardware);
        assert_eq!(hevc.path(true, 3840, 2160), DecodePath::Software);
        assert_eq!(hevc.path(false, 7680, 4320), DecodePath::Software);
        // Nothing installed: nothing, whatever the chip could do.
        let none = of_codec(false, [four_k, four_k], true, MaxPicture::ANY);
        assert_eq!(none.path(false, 640, 360), DecodePath::Unsupported);
        assert_eq!(largest(|_, _| false), None);
    }

    /// The same facts out of a stream's own words.
    #[test]
    fn sequences_are_read_from_their_parameter_sets() {
        let sps = hevc::tests::main10_sps_nal();
        let read = Sequence::of(&VideoCodec::Hevc, &sps).unwrap();
        assert_eq!((read.bit_depth, read.chroma, read.references), (10, 1, 5));
        assert_eq!(read.refusal(&VideoCodec::Hevc), None);
        assert_eq!(Sequence::of(&VideoCodec::Hevc, &[0x44, 0x01, 0xc0]), None);
        assert_eq!(Sequence::of(&VideoCodec::Vp9, &sps), None);
    }
}
