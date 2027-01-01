//! The colour-bar clips that CI plays through the packaged app (`tools/ci/clips`, `tools/ci/picture-test.sh` with
//! VEYLO_PICTURE_CLIP), with an ffmpeg that has libx264 and an x265 of ten bits.
//!
//! The six bars of crates/picture-check (red, green, blue, yellow, magenta, cyan, 384x216), worked out here sample by
//! sample so that what each clip says of its colours is exact:
//!
//!   bars-h264.mp4          H.264 High, 8 bits, BT.709
//!   bars-hevc10.mp4        HEVC Main 10, BT.709
//!   bars-hevc10-hdr10.mp4  HEVC Main 10, BT.2020 PQ (HDR10) with what its studio's display showed; the bars are the
//!                          BT.709 colours at 203 nits (HDR's reference white), so a right HDR or tone-mapped picture
//!                          shows the same six colours as the others
//!   bars-sound.mp4         the app's own clip (apps/veylo/assets/colour-bars.mp4, three minutes) with a track of
//!                          silence beside it, for what a system does with a film that is heard
//!
//! Fifteen seconds at 24 pictures a second; a still picture, so each file is a few kilobytes.

use std::path::Path;

use veylo_base::ensure;
use veylo_base::error::{Context, Result};

use super::{ffmpeg, text};
use crate::root;

const WIDE: usize = 384;
const HIGH: usize = 216;
const RATE: usize = 24;
const SECONDS: usize = 15;
const BARS: [[f64; 3]; 6] = [
    [1., 0., 0.],
    [0., 1., 0.],
    [0., 0., 1.],
    [1., 1., 0.],
    [1., 0., 1.],
    [0., 1., 1.],
];
/// How much of red and of blue brightness has.
const BT709: [f64; 2] = [0.2126, 0.0722];
const BT2020: [f64; 2] = [0.2627, 0.0593];
const TO_BT2020: [[f64; 3]; 3] = [
    [0.6274, 0.3293, 0.0433],
    [0.0691, 0.9195, 0.0114],
    [0.0164, 0.0880, 0.8956],
];

/// Brightness in nits as HDR tells it (SMPTE ST 2084).
fn pq(nits: f64) -> f64 {
    let (m1, m2) = (2610. / 16384., 2523. / 4096. * 128.);
    let (c1, c2, c3) = (3424. / 4096., 2413. / 4096. * 32., 2392. / 4096. * 32.);
    let y = (nits.max(0.) / 10000.).powf(m1);
    ((c1 + c2 * y) / (1. + c3 * y)).powf(m2)
}
fn hdr10(colour: [f64; 3]) -> [f64; 3] {
    TO_BT2020.map(|row| {
        pq(203.
            * row
                .iter()
                .zip(colour)
                .map(|(much, of)| much * of)
                .sum::<f64>())
    })
}
/// Brightness and two differences, in as many bits, between black and white of television.
fn codes([r, g, b]: [f64; 3], [red, blue]: [f64; 2], bits: u32) -> [u16; 3] {
    let y = red * r + (1. - red - blue) * g + blue * b;
    let (cb, cr) = ((b - y) / (2. * (1. - blue)), (r - y) / (2. * (1. - red)));
    let scale = f64::from(1 << (bits - 8));
    let code = |v: f64| (v * scale).round_ties_even() as u16;
    [
        code(16. + 219. * y),
        code(128. + 224. * cb),
        code(128. + 224. * cr),
    ]
}
/// All of a clip, without any packing.
fn film(bits: u32, colour: impl Fn([f64; 3]) -> [u16; 3]) -> Vec<u8> {
    let bars = BARS.map(colour);
    let sample = |v: u16| -> Vec<u8> {
        match bits {
            8 => vec![v as u8],
            _ => v.to_le_bytes().to_vec(),
        }
    };
    let plane = |which: usize, half: usize| {
        let line: Vec<u8> = bars
            .iter()
            .flat_map(|bar| sample(bar[which]).repeat(WIDE / BARS.len() / half))
            .collect();
        line.repeat(HIGH / half)
    };
    let kind = if bits == 8 {
        "C420mpeg2"
    } else {
        "C420p10 XYSCSS=420P10"
    };
    let picture = [b"FRAME\n".to_vec(), plane(0, 1), plane(1, 2), plane(2, 2)].concat();
    let head = format!("YUV4MPEG2 W{WIDE} H{HIGH} F{RATE}:1 Ip A1:1 {kind}\n");
    [head.into_bytes(), picture.repeat(RATE * SECONDS)].concat()
}

const END: [&str; 6] = [
    "-map_metadata",
    "-1",
    "-fflags",
    "+bitexact",
    "-movflags",
    "+faststart",
];
pub fn make(to: &Path) -> Result<()> {
    let clip = |name: &str, how: &[&str], colours: [&str; 3], film: &[u8]| -> Result<()> {
        let to = text(&to.join(name));
        // (The pictures carry what they say of their colours into the encoder and the file.)
        let [primaries, transfer, matrix] = colours;
        let says = format!("setparams=color_primaries={primaries}:color_trc={transfer}:colorspace={matrix}:range=tv");
        let read = ["-f", "yuv4mpegpipe", "-i", "-"];
        ffmpeg(
            &[&read[..], how, &["-vf", &says, "-an"], &END, &[&to]].concat(),
            film,
        )?;
        println!("{name}: {} bytes", std::fs::metadata(&to)?.len());
        Ok(())
    };
    const SDR: [&str; 3] = ["bt709"; 3];
    let h264 = [
        "-c:v",
        "libx264",
        "-profile:v",
        "high",
        "-pix_fmt",
        "yuv420p",
        "-crf",
        "12",
        "-g",
        "48",
    ];
    clip(
        "bars-h264.mp4",
        &h264,
        SDR,
        &film(8, |bar| codes(bar, BT709, 8)),
    )?;
    let x265 = String::from_utf8(ffmpeg(&["-h", "encoder=libx265"], b"")?)?;
    ensure!(
        x265.contains("yuv420p10le"),
        "this ffmpeg has no x265 of ten bits"
    );
    let hevc = [
        "-c:v",
        "libx265",
        "-pix_fmt",
        "yuv420p10le",
        "-tag:v",
        "hvc1",
        "-crf",
        "12",
        "-x265-params",
    ];
    let says =
        "log-level=error:keyint=48:range=limited:colorprim=bt709:transfer=bt709:colormatrix=bt709";
    let ten = film(10, |bar| codes(bar, BT709, 10));
    clip("bars-hevc10.mp4", &[&hevc[..], &[says]].concat(), SDR, &ten)?;
    let says = "log-level=error:keyint=48:range=limited:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:\
                hdr10=1:repeat-headers=1:master-display=G(8500,39850)B(6550,2300)R(35400,14600)WP(15635,16450)\
                L(10000000,50):max-cll=1000,400";
    let bright = film(10, |bar| codes(hdr10(bar), BT2020, 10));
    let colours = ["bt2020", "smpte2084", "bt2020nc"];
    clip(
        "bars-hevc10-hdr10.mp4",
        &[&hevc[..], &[says]].concat(),
        colours,
        &bright,
    )?;

    let (bars, to) = (
        root()?.join("apps/veylo/assets/colour-bars.mp4"),
        to.join("bars-sound.mp4"),
    );
    let (bars, to) = (text(&bars), text(&to));
    let read = [
        "-i",
        &bars,
        "-f",
        "lavfi",
        "-i",
        "anullsrc=r=8000:cl=mono",
        "-map",
        "0:v",
        "-map",
        "1:a",
    ];
    let how = ["-shortest", "-c:v", "copy", "-c:a", "aac", "-b:a", "8k"];
    ffmpeg(&[&read[..], &how, &END, &[&to]].concat(), b"").context("the one with silence")?;
    println!("bars-sound.mp4: {} bytes", std::fs::metadata(&to)?.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_are_told_as_television_does() {
        assert_eq!(codes([1.; 3], BT709, 8), [235, 128, 128]);
        assert_eq!(codes([1., 0., 0.], BT709, 8), [63, 102, 240]);
        assert_eq!((pq(10000.), (pq(203.) * 1000.).round()), (1., 581.));
        let film = film(10, |bar| codes(bar, BT709, 10));
        assert!(
            film.starts_with(b"YUV4MPEG2 W384 H216 F24:1 Ip A1:1 C420p10 XYSCSS=420P10\nFRAME\n")
        );
        let long = 60 + RATE * SECONDS * (6 + WIDE * HIGH * 3);
        assert!(film.len().abs_diff(long) < 8);
    }
}
