use super::*;
use crate::demux::test_util::ffmpeg_sample;

/// 0.3 s, a tone of 440 Hz on the left (and a click) and one of 1500 Hz on the right.
const TONES: &[u8] = include_bytes!("tones.mp3");

/// Bits, the way an encoder writes them.
#[derive(Default)]
struct Out {
    bytes: Vec<u8>,
    bits: usize,
}
impl Out {
    fn put(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            if self.bits.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= ((v >> i & 1) as u8) << (7 - self.bits % 8);
            self.bits += 1;
        }
    }
    /// So long that the next frame begins where this one's head says.
    fn frame(mut self) -> Vec<u8> {
        let length = Header::read(&self.bytes).unwrap().length;
        assert!(
            self.bytes.len() <= length,
            "{} of {length}",
            self.bytes.len()
        );
        self.bytes.resize(length, 0);
        self.bytes
    }
}
fn frames(data: &[u8]) -> Vec<&[u8]> {
    let (mut all, mut rest) = (Vec::new(), data);
    while let Some(h) = Header::read(rest).filter(|h| h.length <= rest.len()) {
        let (one, more) = rest.split_at(h.length);
        all.push(one);
        rest = more;
    }
    all
}
/// All the sound of `data`, frame by frame.
fn play(dec: &mut MpegDecoder, data: &[&[u8]]) -> Vec<f32> {
    let each = data.iter().map(|one| dec.decode(one, 0.).unwrap());
    each.flatten().flat_map(|f| f.samples).collect()
}
/// How strong channel `c` of two is on average, once everything runs.
fn power(sound: &[f32], c: usize) -> f64 {
    let middle = &sound[sound.len() / 4 / 2 * 2..sound.len() * 3 / 4 / 2 * 2];
    let one = middle
        .iter()
        .skip(c)
        .step_by(2)
        .map(|s| f64::from(*s).powi(2));
    one.sum::<f64>() * 2. / middle.len() as f64
}
fn near(what: &str, is: f64, wanted: f64) {
    assert!(
        (is - wanted).abs() <= 0.02 * wanted.max(1e-6),
        "{what}: {is}, not {wanted}"
    );
}

#[test]
fn heads_say_layer_rate_and_length() {
    let of = |b: [u8; 4]| {
        Header::read(&b).map(|h| (h.layer, h.sample_rate, h.channels, h.length, h.samples))
    };
    assert_eq!(
        of([0xff, 0xfb, 0x90, 0x64]),
        Some((3, 44_100, 2, 417, 1152))
    );
    assert_eq!(of([0xff, 0xf3, 0x82, 0xc0]), Some((3, 22_050, 1, 209, 576)));
    assert_eq!(of([0xff, 0xe3, 0x18, 0xc0]), Some((3, 8_000, 1, 72, 576)));
    assert_eq!(
        of([0xff, 0xfd, 0xa4, 0x00]),
        Some((2, 48_000, 2, 576, 1152))
    );
    assert_eq!(of([0xff, 0xff, 0xc4, 0x00]), Some((1, 48_000, 2, 384, 384)));
    // Left open; and what is none: a rate, a bitrate, a layer, a version that do not exist.
    assert_eq!(of([0xff, 0xfb, 0x00, 0x00]), Some((3, 44_100, 2, 0, 1152)));
    for none in [
        [0xff, 0xfb, 0x9c, 0],
        [0xff, 0xfb, 0xf0, 0],
        [0xff, 0xf9, 0x90, 0],
        [0xff, 0xeb, 0x90, 0],
    ] {
        assert_eq!(of(none), None);
    }
}

#[test]
fn tones_come_out_at_their_pitch_and_strength() {
    let sound = play(&mut MpegDecoder::default(), &frames(TONES));
    let rest = &sound[2 * 44_100 / 5..][..2 * 3528];
    for (c, hz) in [(0, 440.), (1, 1500.)] {
        let one: Vec<f64> = rest
            .iter()
            .skip(c)
            .step_by(2)
            .map(|s| f64::from(*s))
            .collect();
        let turn = |f: fn(f64) -> f64| -> f64 {
            let wave = |i: usize| f(i as f64 * hz / 44_100. * std::f64::consts::TAU);
            one.iter()
                .enumerate()
                .map(|(i, s)| s * wave(i))
                .sum::<f64>()
                * 2.
                / one.len() as f64
        };
        // (An encoder of so few bits is not exact to a hundredth.)
        let is = turn(f64::sin).hypot(turn(f64::cos));
        assert!((0.225..0.26).contains(&is), "{hz} Hz: {is}");
        let all = power(rest, c);
        assert!(
            (is * is / 2. - all).abs() < 0.03 * all,
            "{hz} Hz and more: {all}"
        );
    }
}

#[test]
fn a_jump_is_silent_until_everything_is_there_and_right_after() {
    let all = frames(TONES);
    let whole = play(&mut MpegDecoder::default(), &all);
    // (How far a frame reaches back is the first thing after its head.)
    let back = |i: &usize| usize::from(all[*i][4]) << 1 | usize::from(all[*i][5] >> 7);
    let at = (2..all.len() - 3).max_by_key(back).unwrap();
    assert!(back(&at) > 0);
    let mut dec = MpegDecoder::default();
    let after = play(&mut dec, &all[at..]);
    let same = &whole[at * 2304..];
    // (What comes first is the left channel's.)
    let left = after[..1152].iter().step_by(2);
    assert!(left.clone().all(|s| *s == 0.), "sound before it could");
    let right = after.iter().zip(same).skip(2 * 2304);
    assert!(right.clone().count() > 2304 && right.clone().all(|(a, b)| (a - b).abs() < 1e-6));
    assert!(!dec.concealed());
    // The frame it began with has its time, whatever is in it.
    dec.reset();
    let f = dec.decode(all[at], 7.).unwrap();
    assert_eq!((f.len(), f[0].pts_secs, f[0].samples.len()), (1, 7., 2304));
}

#[test]
fn a_packet_may_hold_several_frames() {
    let whole = play(&mut MpegDecoder::default(), &frames(TONES));
    let packet = MpegDecoder::default().decode(TONES, 1.).unwrap();
    assert!((packet[2].pts_secs - 1. - 2304. / 44_100.).abs() < 1e-9);
    assert!(packet.iter().flat_map(|f| &f.samples).eq(&whole));
}

/// A constant value in one of the 32 bands sounds as strong as it is, whichever band it is.
#[test]
fn the_first_two_layers_play_each_band_at_its_level() {
    // Layer I, 48 kHz, 384 kbit/s, stereo: samples of `n + 1` bits, at three steps under full scale.
    for (band, n, both) in [(0, 14, false), (7, 1, false), (20, 6, true), (31, 9, true)] {
        let mut out = Out::default();
        out.put(if both { 0xff_ff_c4_40 } else { 0xff_ff_c4_00 }, 32);
        for b in 0..32 {
            for c in 0..if both && b >= 4 { 1 } else { 2 } {
                out.put(if b == band && c == 0 { n } else { 0 }, 4);
            }
        }
        out.put(6, 6);
        if both {
            out.put(9, 6);
        }
        (0..12).for_each(|_| out.put((1 << (n + 1)) - 2, n + 1));
        let frame = out.frame();
        let sound = play(&mut MpegDecoder::default(), &vec![&frame[..]; 40]);
        let steps = f64::from((1 << (n + 1)) - 1);
        let v = (steps - 1.) / steps / 2.;
        near("Layer I", power(&sound, 0), v * v);
        near(
            "its other side",
            power(&sound, 1),
            if both { v * v / 4. } else { 0. },
        );
    }
    // Layer II, 44.1 kHz, 192 kbit/s: three samples in a number, and one by one.
    for (band, choice, steps, bits) in [
        (1, 1, 3, 5),
        (4, 2, 5, 7),
        (4, 4, 9, 10),
        (4, 3, 7, 3),
        (12, 7, 65_535, 16),
        (25, 2, 5, 7),
    ] {
        let mut out = Out::default();
        out.put(0xff_fd_a0_00, 32);
        for b in 0..30 {
            let width = [4, 3, 2][usize::from(b >= 11) + usize::from(b >= 23)];
            out.put(if b == band { choice } else { 0 }, width);
            out.put(0, width);
        }
        // One level for all of the frame: full scale.
        out.put(2, 2);
        out.put(3, 6);
        for _ in 0..12 {
            let top = steps - 1;
            match steps {
                3 | 5 | 9 => out.put(top * (1 + steps * (1 + steps)), bits),
                _ => (0..3).for_each(|_| out.put(top, bits)),
            }
        }
        let frame = out.frame();
        let sound = play(&mut MpegDecoder::default(), &vec![&frame[..]; 16]);
        let v = f64::from(steps - 1) / f64::from(steps);
        near("Layer II", power(&sound, 0), v * v);
        assert_eq!(power(&sound, 1), 0.);
    }
}

/// How a frame of Layer III is made below.
#[derive(Clone, Copy)]
struct Made {
    /// The second byte of its head: MPEG-1 or 2.
    low: bool,
    mode: u32,
    /// The left channel's only line, and the right one's.
    lines: [Option<usize>; 2],
    /// Kind of block, and whether the lowest bands stay long.
    kind: (u32, bool),
    /// The code for how many bits the right one's levels have, and all of these (of three bits).
    sizes: u32,
    scale: u32,
}
impl Made {
    fn power(self) -> [f64; 2] {
        let mut out = Out::default();
        out.put(
            if self.low {
                0xff_f3_80_00
            } else {
                0xff_fb_90_00
            } | self.mode << 4,
            32,
        );
        let granules = if self.low { 1 } else { 2 };
        out.put(0, if self.low { 8 + 2 } else { 9 + 3 + 8 });
        let mut data = Out::default();
        for _ in 0..granules {
            for c in 0..2 {
                let from = data.bits;
                if c == 1 && self.sizes > 0 {
                    // (All of them have three bits.)
                    let count = if self.low { 21 } else { 11 };
                    (0..count).for_each(|_| data.put(self.scale, 3));
                }
                if let Some(line) = self.lines[c] {
                    // Groups of four that are zero, then one that is not, and its sign.
                    (0..line / 4).for_each(|_| data.put(15, 4));
                    data.put(15 ^ 8 >> (line % 4), 4);
                    data.put(0, 1);
                }
                out.put((data.bits - from) as u32, 12);
                out.put(0, 9);
                // (Six steps of 1.5 dB below one.)
                out.put(204, 8);
                out.put(
                    if c == 1 { self.sizes } else { 0 },
                    if self.low { 9 } else { 4 },
                );
                match self.kind {
                    (0, _) => out.put(0, 23),
                    (kind, mixed) => {
                        out.put(4 | kind, 3);
                        out.put(u32::from(mixed), 1);
                        out.put(0, 19);
                    }
                }
                out.put(1, if self.low { 2 } else { 3 });
            }
        }
        out.bytes.extend(&data.bytes);
        let frame = out.frame();
        let mut dec = MpegDecoder::default();
        let sound = play(&mut dec, &vec![&frame[..]; 40]);
        assert!(!dec.concealed());
        [power(&sound, 0), power(&sound, 1)]
    }
}

#[test]
fn a_line_is_as_strong_in_every_kind_of_block() {
    let made = Made {
        low: false,
        mode: 0,
        lines: [Some(100), Some(101)],
        kind: (0, false),
        sizes: 0,
        scale: 0,
    };
    // One of 18 lines of a band, over 18 of its values, at -9 dB: half of that is the cosine's.
    let long = 0.125 / 2.;
    let [left, right] = made.power();
    near("a long block", left, long);
    near("the line beside it", right, long);
    // A short one is a third as long, and there is one line in one of three.
    for (what, lines) in [("low", 9), ("high", 400)] {
        let [left, _] = Made {
            lines: [Some(lines), None],
            kind: (2, false),
            ..made
        }
        .power();
        near(what, left, long / 3.);
    }
    // In a mixed granule the lowest 36 lines are of a long one.
    let mixed = |line| {
        Made {
            lines: [Some(line), None],
            kind: (2, true),
            ..made
        }
        .power()[0]
    };
    near("below", mixed(9), long);
    near("above", mixed(400), long / 3.);
    near("the low rates", Made { low: true, ..made }.power()[0], long);
}

#[test]
fn both_channels_share_what_the_frame_says() {
    let long = 0.125 / 2.;
    let one = |low, mode, sizes, scale| {
        let kind = (0, false);
        Made {
            low,
            mode,
            lines: [Some(30), None],
            kind,
            sizes,
            scale,
        }
        .power()
    };
    // The sum of both alone: the middle.
    let [left, right] = one(false, 6, 0, 0);
    near("middle, left", left, long / 2.);
    near("middle, right", right, long / 2.);
    // The left one's sound from one of seven directions, or from none.
    for step in 0..7 {
        let (l, r) = (f64::from(step) * std::f64::consts::PI / 12.).sin_cos();
        let [left, right] = one(false, 5, 11, step);
        near("direction, left", left, long * (l / (l + r)).powi(2));
        near("direction, right", right, long * (r / (l + r)).powi(2));
    }
    let [left, right] = one(false, 5, 11, 7);
    near("no direction, left", left, long);
    assert_eq!(right, 0.);
    // At the low rates one of the two is quieter, by two or by four steps to a half.
    for (coarse, step) in [(0, 0u32), (0, 1), (0, 4), (1, 3), (1, 6)] {
        let less = 2f64.powf(-f64::from(step.div_ceil(2)) / if coarse == 1 { 1. } else { 2. });
        let [left, right] = one(true, 5, 129 << 1 | coarse, step);
        near(
            "low, left",
            left,
            if step % 2 == 1 { long * less } else { long },
        );
        near(
            "low, right",
            right,
            if step % 2 == 1 { long } else { long * less },
        );
    }
}

#[test]
fn damage_costs_no_more_than_its_sound() {
    let all = frames(TONES);
    crate::robust::hammer(
        "mpeg",
        &TONES[..all[..4].iter().map(|f| f.len()).sum()],
        |data| {
            let mut dec = MpegDecoder::default();
            let frames = dec.decode(&data, 0.).unwrap_or_default();
            assert!(frames
                .iter()
                .flat_map(|f| &f.samples)
                .all(|s| s.is_finite()));
            !frames.is_empty()
        },
    );
    // A frame that is cut short, and one whose head makes no sense, in the middle of others.
    let mut dec = MpegDecoder::default();
    dec.decode(all[0], 0.).unwrap();
    assert_eq!(
        dec.decode(&all[1][..20], 0.).unwrap()[0].samples.len(),
        2304
    );
    assert!(dec.concealed());
    assert!(dec.decode(&[0xff; 100], 0.).is_err());
    dec.decode(all[2], 0.).unwrap();
}

/// Every layer at every rate, against the decoder everybody has.
#[test]
fn it_sounds_as_another_decoder_has_it() {
    let sound = "aevalsrc=0.3*sin(2*PI*(200+900*t)*t)+0.2*random(0)*lt(mod(t\\,0.4)\\,0.1)|0.3*sin(2*PI*700*t)+0.1*random(1):c=stereo:s=48000:d=2";
    let mut cases = vec![
        ("mp2", "44100", "2", "192k"),
        ("mp2", "48000", "1", "56k"),
        ("mp2", "24000", "2", "64k"),
    ];
    for rate in [
        "48000", "44100", "32000", "24000", "22050", "16000", "12000", "11025", "8000",
    ] {
        cases.push((
            "libmp3lame",
            rate,
            "2",
            if rate.len() == 5 && rate > "30000" {
                "128k"
            } else {
                "48k"
            },
        ));
    }
    cases.push(("libmp3lame", "44100", "1", "64k"));
    for (encoder, rate, channels, bitrate) in cases {
        let name = format!(
            "{encoder}-{rate}-{channels}.{}",
            if encoder == "mp2" { "mp2" } else { "mp3" }
        );
        let args = [
            "-f",
            "lavfi",
            "-i",
            sound,
            "-ar",
            rate,
            "-ac",
            channels,
            "-c:a",
            encoder,
            "-b:a",
            bitrate,
            "-write_xing",
            "0",
            "-id3v2_version",
            "0",
        ];
        let args = if encoder == "mp2" {
            &args[..14]
        } else {
            &args[..]
        };
        let Some(path) = ffmpeg_sample(&name, args) else {
            return;
        };
        let data = std::fs::read(&path).unwrap();
        let from = path.to_string_lossy().into_owned();
        let args = ["-flags2", "+skip_manual", "-i", &from, "-f", "f32le"];
        let theirs = ffmpeg_sample(&format!("{name}.raw"), &args).unwrap();
        let want: Vec<f32> = std::fs::read(&theirs)
            .unwrap()
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        let _ = (std::fs::remove_file(path), std::fs::remove_file(theirs));
        let ours = play(&mut MpegDecoder::default(), &frames(&data));
        assert_eq!(ours.len(), want.len(), "{name}");
        let most = ours
            .iter()
            .zip(&want)
            .map(|(a, b)| (a - b).abs())
            .fold(0., f32::max);
        // (Theirs rounds the samples of Layer II to whole numbers on the way.)
        let apart = if encoder == "mp2" { 1e-4 } else { 1e-5 };
        assert!(most < apart, "{name}: {most} apart");
    }
}
