//! The decoder against ffmpeg's float output: files ffmpeg encodes, and
//! made-up streams that use every tool and codebook (no encoder does).
//! Without ffmpeg the comparisons are skipped.

use super::*;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// ffmpeg's noise generator starts here: with the same start, substituted
/// noise is comparable sample by sample.
const FFMPEG_NOISE_SEED: u32 = 0x1f2e_3d4c;

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("veylo-aac-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn have_ffmpeg() -> bool {
    let found = Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !found {
        eprintln!("no ffmpeg; skipping reference comparison");
    }
    found
}

/// ffmpeg's decode of `path` as interleaved f32.
fn reference(path: &Path) -> Vec<f32> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-i"])
        .arg(path)
        .args(["-f", "f32le", "-c:a", "pcm_f32le", "-"])
        .output()
        .expect("run ffmpeg");
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "ffmpeg: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

fn adts_frames(data: &[u8]) -> Vec<&[u8]> {
    let (mut frames, mut rest) = (Vec::new(), data);
    while !rest.is_empty() {
        let h = AdtsHeader::parse(rest).expect("ADTS header");
        frames.push(&rest[..h.frame_len]);
        rest = &rest[h.frame_len..];
    }
    frames
}

/// Decode a whole ADTS file: samples and channel count.
fn decode_adts(data: &[u8]) -> (Vec<f32>, usize) {
    let mut dec = AacDecoder::new(&[], 0, 0).unwrap();
    dec.random = FFMPEG_NOISE_SEED;
    let (mut samples, mut channels, mut pts) = (Vec::new(), 0, 0.0);
    for packet in adts_frames(data) {
        for f in dec.decode(packet, pts).unwrap() {
            assert_eq!(f.pts_secs, pts);
            channels = usize::from(f.channels);
            pts += 1024.0 / f64::from(f.sample_rate);
            samples.extend_from_slice(&f.samples);
        }
    }
    assert!(!dec.warned, "a frame was concealed");
    (samples, channels)
}

/// Signal to error ratio of each channel, in dB.
fn snr(reference: &[f32], ours: &[f32], channels: usize) -> Vec<f64> {
    assert_eq!(reference.len(), ours.len(), "length");
    (0..channels)
        .map(|c| {
            let (mut signal, mut error) = (0.0f64, 0.0f64);
            for (r, o) in reference
                .iter()
                .zip(ours)
                .skip(c)
                .step_by(channels)
                .map(|(r, o)| (f64::from(*r), f64::from(*o)))
            {
                signal += r * r;
                error += (r - o) * (r - o);
            }
            if error == 0.0 {
                return 999.0;
            }
            10.0 * (signal / error).log10()
        })
        .collect()
}

/// A tone, a modulated overtone, bursts (block switching) and some noise.
fn voice(c: usize) -> String {
    let f = 180.0 * 1.45f64.powi(c as i32) + 3.0;
    format!(
        "0.25*sin(2*PI*{f}*t)+0.1*sin(2*PI*{}*t)*(0.6+0.4*sin(2*PI*1.7*t))\
         +0.2*exp(-40*mod(t+{}\\,0.4))*sin(2*PI*{}*t)+0.03*(random({c})-0.5)",
        f * 2.0 + 7.0,
        c as f64 * 0.05,
        f * 9.0 + 11.0,
    )
}

fn encode(
    dir: &Path,
    name: &str,
    layout: &str,
    channels: usize,
    rate: u32,
    extra: &[&str],
) -> PathBuf {
    let path = dir.join(name);
    let voices: Vec<String> = (0..channels).map(voice).collect();
    let src = format!("aevalsrc='{}':s={rate}:c={layout}:d=3", voices.join("|"));
    let status = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
        ])
        .arg(src)
        .args(["-c:a", "aac"])
        .args(extra)
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg encode");
    path
}

#[test]
fn ffmpeg_encodes_match_its_own_decoder() {
    if !have_ffmpeg() {
        return;
    }
    let dir = Scratch::new("encodes");
    for (name, layout, channels, rate, extra) in [
        ("mono", "mono", 1, 44_100, &["-b:a", "64k"][..]),
        ("stereo", "stereo", 2, 48_000, &["-b:a", "160k"][..]),
        ("stereo-low", "stereo", 2, 44_100, &["-b:a", "48k"][..]),
        (
            "stereo-fast",
            "stereo",
            2,
            32_000,
            &["-aac_coder", "fast", "-b:a", "96k"][..],
        ),
        ("stereo-24k", "stereo", 2, 24_000, &["-b:a", "48k"][..]),
        ("stereo-96k", "stereo", 2, 96_000, &["-b:a", "256k"][..]),
        ("stereo-8k", "stereo", 2, 8_000, &["-b:a", "24k"][..]),
        ("3.0", "3.0", 3, 48_000, &["-b:a", "192k"][..]),
        ("4.0", "4.0", 4, 48_000, &["-b:a", "224k"][..]),
        ("5.0", "5.0", 5, 48_000, &["-b:a", "320k"][..]),
        ("5.1", "5.1", 6, 48_000, &["-b:a", "384k"][..]),
        ("5.1-low", "5.1", 6, 44_100, &["-b:a", "160k"][..]),
    ] {
        let path = encode(
            &dir.0,
            &format!("{name}.aac"),
            layout,
            channels,
            rate,
            extra,
        );
        let expected = reference(&path);
        let (ours, out_channels) = decode_adts(&std::fs::read(&path).unwrap());
        if layout == "4.0" {
            // The mono surround goes to both surrounds.
            assert_eq!(out_channels, 5);
            let k = std::f32::consts::FRAC_1_SQRT_2;
            let widened: Vec<f32> = expected
                .chunks_exact(4)
                .flat_map(|f| [f[0], f[1], f[2], f[3] * k, f[3] * k])
                .collect();
            let db = snr(&widened, &ours, 5);
            eprintln!("{name}: {db:.1?} dB");
            assert!(db.iter().all(|&d| d > 100.0), "{name}: {db:?}");
            continue;
        }
        assert_eq!(out_channels, channels, "{name}");
        let db = snr(&expected, &ours, channels);
        eprintln!("{name}: {db:.1?} dB");
        assert!(db.iter().all(|&d| d > 100.0), "{name}: {db:?}");
    }
}

// ---------------------------------------------------------------------------
// Made-up streams
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }

    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }

    fn between(&mut self, lo: i32, hi: i32) -> i32 {
        lo + self.below((hi - lo + 1) as usize) as i32
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
}

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    fn put(&mut self, value: u32, n: u32) {
        for i in (0..n).rev() {
            if self.bits.is_multiple_of(8) {
                self.bytes.push(0);
            }
            let bit = (value >> i & 1) as u8;
            *self.bytes.last_mut().unwrap() |= bit << (7 - self.bits % 8);
            self.bits += 1;
        }
    }

    fn align(&mut self) {
        self.bits = self.bytes.len() * 8;
    }

    /// The codeword of `symbol`.
    fn huffman(&mut self, book: &Book, symbol: usize) {
        let (mut code, mut index) = (0u32, 0usize);
        for (i, &count) in book.counts.iter().enumerate() {
            code <<= 1;
            for _ in 0..count {
                if usize::from(book.symbols[index]) == symbol {
                    return self.put(code, i as u32 + 1);
                }
                code += 1;
                index += 1;
            }
        }
        panic!("no symbol {symbol}");
    }

    fn delta(&mut self, d: i32) {
        self.huffman(&tables::SCALEFACTOR, (d + 60) as usize);
    }
}

struct Maker {
    rng: Rng,
    rate_index: usize,
    /// Last window sequence per channel: only legal successions are made.
    sequences: [u8; 8],
}

impl Maker {
    fn info(&mut self, w: &mut BitWriter, ch: usize) -> WindowInfo {
        let sequence = match (self.sequences[ch], self.rng.below(3)) {
            (ONLY_LONG | LONG_STOP, 0) => LONG_START,
            (ONLY_LONG | LONG_STOP, _) => ONLY_LONG,
            (_, 0) => LONG_STOP,
            _ => EIGHT_SHORT,
        };
        self.sequences[ch] = sequence;
        let bands = &BANDS[self.rate_index];
        w.put(0, 1);
        w.put(u32::from(sequence), 2);
        let shape = self.rng.below(2);
        w.put(shape as u32, 1);
        let mut info = WindowInfo {
            sequence,
            shape,
            ..WindowInfo::LONG
        };
        if sequence == EIGHT_SHORT {
            info.max_sfb = self.rng.below(bands.short.len());
            w.put(info.max_sfb as u32, 4);
            info.groups = 1;
            for _ in 1..8 {
                let same = self.rng.one_in(2);
                w.put(u32::from(same), 1);
                if same {
                    info.group_len[info.groups - 1] += 1;
                } else {
                    info.groups += 1;
                }
            }
        } else {
            info.max_sfb = self.rng.below(bands.long.len());
            w.put(info.max_sfb as u32, 6);
            w.put(0, 1);
        }
        info
    }

    fn channel(
        &mut self,
        w: &mut BitWriter,
        ch: usize,
        common: Option<WindowInfo>,
        ms: Option<u32>,
    ) {
        let global_gain = self.rng.between(110, 150);
        w.put(global_gain as u32, 8);
        let info = common.unwrap_or_else(|| self.info(w, ch));
        let bands = &BANDS[self.rate_index];
        let short = info.is_short();
        let edges = info.edges(bands);
        // Sections.
        let bits = if short { 3 } else { 5 };
        let escape = (1usize << bits) - 1;
        let mut books = vec![vec![0u8; info.max_sfb]; info.groups];
        for group in &mut books {
            let mut sfb = 0;
            while sfb < info.max_sfb {
                let mut book = self.rng.below(16) as u8;
                let pair_only = matches!(book, INTENSITY_HCB | INTENSITY_HCB2);
                let noise = book == NOISE_HCB && ms.is_some_and(|mode| mode != 0);
                if book == RESERVED_HCB || (pair_only && ms.is_none()) || noise {
                    book = self.rng.below(12) as u8;
                }
                let len = 1 + self.rng.below(info.max_sfb - sfb);
                w.put(u32::from(book), 4);
                let mut rest = len;
                while rest >= escape {
                    w.put(escape as u32, bits);
                    rest -= escape;
                }
                w.put(rest as u32, bits);
                group[sfb..sfb + len].fill(book);
                sfb += len;
            }
        }
        // Scalefactors: codebooks with large values get small ones.
        let (mut scale, mut noise, mut position) = (global_gain, global_gain - 90, 0);
        let mut first_noise = true;
        for &book in books.iter().flatten() {
            match book {
                ZERO_HCB => {}
                NOISE_HCB => {
                    let target = self.rng.between(20, 50);
                    if std::mem::take(&mut first_noise) {
                        w.put((target - noise + 256) as u32, 9);
                    } else {
                        w.delta(target - noise);
                    }
                    noise = target;
                }
                INTENSITY_HCB | INTENSITY_HCB2 => {
                    let target = self.rng.between(-10, 20);
                    w.delta(target - position);
                    position = target;
                }
                _ => {
                    let target = match book {
                        ESC_HCB => self.rng.between(90, 105),
                        _ => self.rng.between(115, 140),
                    };
                    w.delta(target - scale);
                    scale = target;
                }
            }
        }
        // Pulses.
        let count = 1 + self.rng.below(4);
        let start = self.rng.below(info.max_sfb.max(1)).min(20);
        let mut at = usize::from(edges[start]);
        // Two pulses on one line, or one where nothing is coded, are left
        // to each decoder: not made here.
        let list: Vec<(usize, i32)> = (0..count)
            .map(|_| (self.rng.between(1, 31) as usize, self.rng.between(0, 15)))
            .collect();
        let coded = |at: usize| {
            (0..info.max_sfb).any(|b| {
                (edges[b]..edges[b + 1]).contains(&(at as u16))
                    && (1..=ESC_HCB).contains(&books[0][b])
            })
        };
        let pulses = !short
            && list.iter().all(|&(offset, _)| {
                at += offset;
                coded(at)
            });
        w.put(u32::from(pulses), 1);
        if pulses {
            w.put(count as u32 - 1, 2);
            w.put(start as u32, 6);
            for (offset, amplitude) in list {
                w.put(offset as u32, 5);
                w.put(amplitude as u32, 4);
            }
        }
        // TNS.
        let tns = self.rng.one_in(2);
        w.put(u32::from(tns), 1);
        if tns {
            let (count_bits, length_bits, order_bits, max_order) =
                if short { (1, 4, 3, 7) } else { (2, 6, 5, 12) };
            for _ in 0..if short { 8 } else { 1 } {
                let count = self.rng.below(1 << count_bits);
                w.put(count as u32, count_bits);
                if count == 0 {
                    continue;
                }
                let resolution = self.rng.below(2) as u32;
                w.put(resolution, 1);
                for _ in 0..count {
                    w.put(self.rng.below(1 << length_bits) as u32, length_bits);
                    let order = self.rng.below(max_order + 1);
                    w.put(order as u32, order_bits);
                    if order == 0 {
                        continue;
                    }
                    w.put(self.rng.below(2) as u32, 1);
                    let compress = self.rng.below(2) as u32;
                    w.put(compress, 1);
                    let bits = resolution + 3 - compress;
                    for i in 0..order {
                        // Strong first coefficients, mild ones after: a
                        // random strong filter would only amplify rounding.
                        let limit = if i < 2 { (1 << (bits - 1)) - 1 } else { 1 };
                        let v = self.rng.between(-limit, limit);
                        w.put(v as u32 & ((1 << bits) - 1), bits);
                    }
                }
            }
        }
        w.put(0, 1); // gain control
        for (g, group) in books.iter().enumerate() {
            for (sfb, &book) in group.iter().enumerate() {
                if !(1..=ESC_HCB).contains(&book) {
                    continue;
                }
                let lines = usize::from(edges[sfb + 1] - edges[sfb]) * info.group_len[g];
                let (per_word, base, low) = packing(usize::from(book));
                for _ in 0..lines / per_word {
                    let digits: Vec<usize> = (0..per_word).map(|_| self.rng.below(base)).collect();
                    let symbol = digits.iter().fold(0, |s, d| s * base + d);
                    w.huffman(&tables::SPECTRAL[usize::from(book) - 1], symbol);
                    if low < 0 {
                        continue;
                    }
                    for _ in digits.iter().filter(|&&d| d != 0) {
                        w.put(self.rng.below(2) as u32, 1);
                    }
                    for _ in digits.iter().filter(|&&d| d == 16) {
                        // Mostly small escapes, now and then a huge one.
                        let extra = if self.rng.one_in(40) {
                            self.rng.below(9) as u32
                        } else {
                            0
                        };
                        w.put((1 << (extra + 1)) - 2, extra + 1);
                        w.put(self.rng.next() & ((1 << (extra + 4)) - 1), extra + 4);
                    }
                }
            }
        }
    }

    /// One raw data block of `elements`.
    fn block(&mut self, elements: &[(Element, u8)], program: Option<&ProgramConfig>) -> Vec<u8> {
        let mut w = BitWriter::default();
        if let Some(p) = program {
            w.put(5, 3);
            write_program(&mut w, p, self.rate_index);
        }
        let mut ch = 0;
        for &(kind, tag) in elements {
            if self.rng.one_in(4) {
                // Data and fill elements in between.
                let n = self.rng.below(300);
                w.put(4, 3);
                w.put(0, 4);
                w.put(1, 1);
                w.put(n.min(255) as u32, 8);
                if n >= 255 {
                    w.put(n as u32 - 255, 8);
                }
                w.align();
                for _ in 0..n {
                    w.put(self.rng.next() & 255, 8);
                }
                let n = self.rng.below(40);
                w.put(6, 3);
                w.put(n.min(15) as u32, 4);
                if n >= 15 {
                    w.put(n as u32 - 14, 8);
                }
                for _ in 0..n {
                    w.put(0, 8);
                }
            }
            match kind {
                Element::Single | Element::Lfe => {
                    w.put(if kind == Element::Lfe { 3 } else { 0 }, 3);
                    w.put(u32::from(tag), 4);
                    self.channel(&mut w, ch, None, None);
                    ch += 1;
                }
                Element::Pair => {
                    w.put(1, 3);
                    w.put(u32::from(tag), 4);
                    // Only channels whose windows agree can share them.
                    let common =
                        self.sequences[ch] == self.sequences[ch + 1] && !self.rng.one_in(3);
                    w.put(u32::from(common), 1);
                    let info = common.then(|| {
                        let info = self.info(&mut w, ch);
                        self.sequences[ch + 1] = self.sequences[ch];
                        let mode = self.rng.below(3) as u32;
                        w.put(mode, 2);
                        if mode == 1 {
                            for _ in 0..info.groups * info.max_sfb {
                                w.put(self.rng.below(2) as u32, 1);
                            }
                        }
                        (info, mode)
                    });
                    let (info, mode) = info.unzip();
                    self.channel(&mut w, ch, info, None);
                    self.channel(&mut w, ch + 1, info, mode);
                    ch += 2;
                }
            }
        }
        w.put(7, 3);
        w.bytes
    }
}

fn write_program(w: &mut BitWriter, p: &ProgramConfig, rate_index: usize) {
    w.put(0, 4);
    w.put(1, 2);
    w.put(rate_index as u32, 4);
    for list in [&p.front, &p.side, &p.back] {
        w.put(list.len() as u32, 4);
    }
    w.put(p.lfe.len() as u32, 2);
    w.put(0, 3 + 4 + 3);
    for &(pair, tag) in p.front.iter().chain(&p.side).chain(&p.back) {
        w.put(u32::from(pair), 1);
        w.put(u32::from(tag), 4);
    }
    for &tag in &p.lfe {
        w.put(u32::from(tag), 4);
    }
    w.align();
    w.put(0, 8);
}

fn adts(block: &[u8], rate_index: usize, channel_config: u32) -> Vec<u8> {
    let mut w = BitWriter::default();
    w.put(0xFFF1, 16);
    w.put(1, 2);
    w.put(rate_index as u32, 4);
    w.put(0, 1);
    w.put(channel_config, 3);
    w.put(0, 4);
    w.put(block.len() as u32 + 7, 13);
    w.put(0x7FF, 11);
    w.put(0, 2);
    w.bytes.extend_from_slice(block);
    w.bytes
}

/// `count` ADTS frames of a made-up stream.
fn made_up(seed: u64, rate_index: usize, config: u8, count: usize) -> Vec<u8> {
    let mut maker = Maker {
        rng: Rng(seed * 0x9E37_79B9 + 1),
        rate_index,
        sequences: [ONLY_LONG; 8],
    };
    let mut elements = Elements::of_config(config);
    let mut tags = [0u8; 3];
    for e in &mut elements.list[..elements.len] {
        let next = &mut tags[e.0 as usize];
        e.1 = *next;
        *next += 1;
    }
    let mut out = Vec::new();
    for _ in 0..count {
        let (sequences, mut block) = (maker.sequences, vec![0; 9000]);
        while block.len() > 8000 {
            maker.sequences = sequences;
            block = maker.block(elements.as_slice(), None);
        }
        out.extend(adts(&block, rate_index, u32::from(config)));
    }
    out
}

/// Like the encodes above, but with every window sequence, shape, grouping,
/// codebook, pulse, TNS filter, M/S mode, intensity and noise band.
///
/// Noise in both channels of an M/S band is left out: there the standard
/// asks for the same noise twice, which ffmpeg does not do.
#[test]
fn made_up_streams_match_ffmpeg() {
    if !have_ffmpeg() {
        return;
    }
    let dir = Scratch::new("madeup");
    let mut worst = f64::MAX;
    for seed in 0..26u64 {
        let rate_index = seed as usize % 13;
        let config = [1, 2, 2, 3, 5, 6, 7][seed as usize % 7];
        let data = made_up(seed, rate_index, config, 60);
        let path = dir.0.join(format!("{seed}.aac"));
        std::fs::write(&path, &data).unwrap();
        let expected = reference(&path);
        let (ours, channels) = decode_adts(&data);
        let db = snr(&expected, &ours, channels);
        eprintln!(
            "seed {seed} rate {} config {config}: {db:.1?} dB",
            RATES[rate_index]
        );
        worst = db.iter().copied().fold(worst, f64::min);
    }
    assert!(worst > 90.0, "worst channel {worst:.1} dB");
}

/// Layouts from a program config element, in the stream (ADTS) and in the
/// AudioSpecificConfig: right speakers, and the same sound as ffmpeg.
#[test]
fn program_config_layouts() {
    use Element::{Lfe, Pair, Single};
    let k = std::f32::consts::FRAC_1_SQRT_2;
    // 7.1 with its tags out of the usual order.
    let p71 = ProgramConfig {
        front: vec![(false, 2), (true, 1)],
        side: vec![(true, 0)],
        back: vec![(true, 5)],
        lfe: vec![3],
    };
    let e71 = [(Single, 2), (Pair, 1), (Pair, 0), (Pair, 5), (Lfe, 3)];
    let routes: Vec<_> = [2, 0, 1, 6, 7, 4, 5, 3]
        .iter()
        .enumerate()
        .map(|(source, &slot)| (source, slot, 1.0))
        .collect();
    let layout = Layout::new(&e71, Some(&p71));
    assert_eq!((layout.channels, &layout.routes), (8, &routes));
    // Two "back" pairs are sides and backs, whatever the order they come in.
    let back2 = ProgramConfig {
        front: vec![(false, 0), (true, 0)],
        back: vec![(true, 1), (true, 2)],
        lfe: vec![0],
        ..Default::default()
    };
    let e = [(Single, 0), (Pair, 0), (Pair, 1), (Pair, 2), (Lfe, 0)];
    assert_eq!(Layout::new(&e, Some(&back2)).routes, routes);
    // A program that names other elements is not believed.
    let e = [(Single, 0), (Pair, 0), (Pair, 1), (Lfe, 0)];
    let plain = Layout::new(&e, None);
    assert_eq!(Layout::new(&e, Some(&p71)), plain);
    assert_eq!(plain.channels, 6);
    // Quad, dual mono, 2.1 (no centre in the count-based layouts), a lone
    // back centre, 6.1.
    let quad = Layout::new(&[(Pair, 0), (Pair, 1)], None);
    assert_eq!(quad.channels, 4);
    let dual = Layout::new(&[(Single, 0), (Single, 1)], None);
    assert_eq!(
        (dual.channels, dual.routes),
        (2, vec![(0, 0, 1.0), (1, 1, 1.0)])
    );
    assert_eq!(Layout::new(&[(Pair, 0), (Lfe, 0)], None).channels, 6);
    let c4 = Layout::new(Elements::of_config(4).as_slice(), None);
    assert_eq!(c4.channels, 5);
    assert!(c4.routes.contains(&(3, 3, k)) && c4.routes.contains(&(3, 4, k)));
    assert_eq!(
        Layout::new(Elements::of_config(11).as_slice(), None).channels,
        7
    );

    let mut maker = Maker {
        rng: Rng(99),
        rate_index: 3,
        sequences: [ONLY_LONG; 8],
    };
    let mut data = Vec::new();
    let mut raw = Vec::new();
    for i in 0..30 {
        let (sequences, mut block) = (maker.sequences, vec![0; 9000]);
        while block.len() > 8000 {
            maker.sequences = sequences;
            block = maker.block(&e71, (i == 0).then_some(&p71));
        }
        data.extend(adts(&block, 3, 0));
        raw.push(block);
    }
    let (ours, channels) = decode_adts(&data);
    assert_eq!(channels, 8);
    if have_ffmpeg() {
        let dir = Scratch::new("pce");
        let path = dir.0.join("pce.aac");
        std::fs::write(&path, &data).unwrap();
        // ffmpeg's versions order the channels of such a program differently:
        // each of ours is one of its own, whichever.
        let reference = reference(&path);
        let mut free: Vec<usize> = (0..8).collect();
        for c in 0..8 {
            let one = |all: &[f32], c: usize| -> Vec<f32> {
                all.iter().skip(c).step_by(8).copied().collect()
            };
            let mine = one(&ours, c);
            let twin = free
                .iter()
                .position(|&r| snr(&one(&reference, r), &mine, 1)[0] > 90.0);
            free.remove(twin.unwrap_or_else(|| panic!("channel {c} is none of ffmpeg's")));
        }
    }
    // The same blocks without ADTS, the program in the configuration.
    let mut asc = BitWriter::default();
    asc.put(2, 5);
    asc.put(3, 4);
    asc.put(0, 4 + 3);
    write_program(&mut asc, &p71, 3);
    let mut dec = AacDecoder::new(&asc.bytes, 0, 0).unwrap();
    dec.random = FFMPEG_NOISE_SEED;
    let again: Vec<f32> = raw
        .iter()
        .flat_map(|b| dec.decode(b, 0.0).unwrap().remove(0).samples)
        .collect();
    assert!(again == ours);
}

/// However HE-AAC is signalled in the configuration, all of it comes out at
/// twice the core's rate from the first frame on, stereo where one channel is
/// to become two.
#[test]
fn he_aac_configurations_open_with_the_doubled_rate() {
    let known = |asc: &[u8]| {
        let config = AacDecoder::new(asc, 48_000, 2).unwrap().config;
        (config.replicated, config.parametric)
    };
    // LC and nothing else; expressly nothing else; SBR and PS as padding.
    assert_eq!(known(&[0x13, 0x10]), (None, false));
    assert_eq!(known(&[0x13, 0x10, 0x56, 0xE5, 0x00]), (Some(false), false));
    assert_eq!(
        known(&[0x13, 0x88, 0x56, 0xE5, 0xA5, 0x48, 0x80]),
        (Some(true), true)
    );
    for (asc, channels) in [
        (&[0x2B, 0x11, 0x88, 0x00][..], 2), // SBR: 24 kHz core, 48 kHz output, stereo
        (&[0xEB, 0x09, 0x88, 0x00][..], 2), // SBR and PS, mono core
        (&[0x13, 0x10, 0x56, 0xE5, 0x98][..], 2), // LC with a backward-compatible extension
        (&[0x13, 0x10][..], 0),             // LC
    ] {
        let mut dec = AacDecoder::new(asc, 48_000, 2).unwrap();
        assert_eq!(dec.config.sample_rate, 24_000, "{asc:x?}");
        let data = made_up(3, 6, dec.config.channel_config, 3);
        for (i, f) in adts_frames(&data).iter().enumerate() {
            let pts = i as f64 * 1024.0 / 24_000.0;
            let out = dec.decode(&f[7..], pts).unwrap();
            let (rate, samples) = match channels {
                0 => (24_000, 2 * 1024),
                n => (48_000, n * 2048),
            };
            assert_eq!((out.len(), out[0].samples.len()), (1, samples));
            assert_eq!((out[0].sample_rate, out[0].pts_secs), (rate, pts));
        }
        assert!(!dec.warned);
    }
    // Main, SSR, LTP, scalable, ER, xHE-AAC; 960-sample frames.
    for asc in [
        [0x09, 0x90],
        [0x19, 0x90],
        [0x21, 0x90],
        [0x31, 0x90],
        [0x89, 0x90],
        [0xF9, 0x46],
        [0x11, 0x94],
    ] {
        let err = AacDecoder::new(&asc, 48_000, 2).unwrap_err();
        assert!(
            matches!(err, PlayerError::UnsupportedCodec(_)),
            "{asc:x?}: {err:?}"
        );
    }
}

/// Coupling channels are read over: the rest sounds as if they were not there.
#[test]
fn coupling_channels_are_skipped() {
    let mut maker = Maker {
        rng: Rng(7),
        rate_index: 4,
        sequences: [ONLY_LONG; 8],
    };
    let mut dec = AacDecoder::new(&[0x12, 0x10], 0, 0).unwrap();
    let mut plain = AacDecoder::new(&[0x12, 0x10], 0, 0).unwrap();
    for _ in 0..40 {
        // A coupling channel for both sides of the pair, its gains per band.
        let mut w = BitWriter::default();
        w.put(2, 3);
        w.put(0, 4);
        w.put(0, 1);
        w.put(0, 3);
        w.put(1, 1);
        w.put(0, 4);
        w.put(3, 2);
        w.put(0, 4);
        maker.channel(&mut w, 7, None, None);
        w.put(1, 1); // one common gain for the second list
        w.delta(-3);
        let coupled = maker.block(&[(Element::Pair, 0)], None);
        let expected = plain.decode(&coupled, 0.0).unwrap();
        for byte in &coupled {
            w.put(u32::from(*byte), 8);
        }
        let got = dec.decode(&w.bytes, 0.0).unwrap();
        // Data elements align to bytes, which the prefix shifted: such
        // blocks do not parse any more.
        if dec.concealed() {
            dec = AacDecoder::new(&[0x12, 0x10], 0, 0).unwrap();
            plain = AacDecoder::new(&[0x12, 0x10], 0, 0).unwrap();
            continue;
        }
        assert!(got[0].samples == expected[0].samples);
    }
}

#[test]
fn stereo_to_surround_mid_stream() {
    let mut dec = AacDecoder::new(&[0x11, 0x90], 48_000, 2).unwrap();
    let stereo = made_up(1, 3, 2, 10);
    let surround = made_up(5, 3, 6, 10);
    let mut channels = Vec::new();
    for f in adts_frames(&stereo).iter().chain(&adts_frames(&surround)) {
        // Raw blocks: only their elements tell of the change.
        channels.push(dec.decode(&f[7..], 0.0).unwrap()[0].channels);
    }
    assert_eq!(channels[..11], [2; 11], "one odd frame is taken for damage");
    assert_eq!(channels[11..], [6; 9]);
}

/// Damaged packets: no panic, and always the frame's worth of time.
#[test]
fn damaged_packets_keep_time_and_do_not_panic() {
    let mut rng = Rng(0xDEAD_BEEF);
    let mut concealed = 0;
    for seed in 0..12u64 {
        let config = [1, 2, 6, 7][seed as usize % 4];
        let data = made_up(seed, seed as usize % 13, config, 12);
        let frames = adts_frames(&data);
        let mut dec = AacDecoder::new(&[], 0, 0).unwrap();
        dec.decode(frames[0], 0.0).unwrap();
        for round in 0..150 {
            let mut f = frames[rng.below(frames.len())].to_vec();
            // Mostly raw blocks, so the damage reaches the parser.
            let start = if round % 10 == 0 { 0 } else { 7 };
            f.drain(..start);
            for _ in 0..1 + rng.below(6) {
                let at = rng.below(f.len());
                match rng.below(4) {
                    0 => f[at] = rng.next() as u8,
                    1 => f[at] ^= 1 << rng.below(8),
                    2 => f.truncate(at.max(1)),
                    _ => f[at..].fill(if rng.one_in(2) { 0xFF } else { 0 }),
                }
            }
            let Ok(out) = dec.decode(&f, 1.0) else {
                continue; // an ADTS header of another profile
            };
            concealed += usize::from(dec.concealed());
            if start == 7 {
                assert_eq!(out.len(), 1);
            }
            for o in &out {
                assert_eq!(o.samples.len(), 1024 * usize::from(o.channels));
                assert!((1..=8).contains(&o.channels));
            }
        }
        let noise: Vec<u8> = (0..4000).map(|_| rng.next() as u8).collect();
        for n in [1, 2, 3, 7, 9, 100, 4000] {
            assert!(dec.decode(&noise[..n], 0.0).is_ok());
        }
        assert!(dec.channels.len() <= MAX_CHANNELS);
    }
    assert!(
        concealed > 300,
        "the damage did reach the decoder: {concealed}"
    );
    // Random configurations.
    for _ in 0..20_000 {
        let asc: Vec<u8> = (0..rng.below(40)).map(|_| rng.next() as u8).collect();
        let _ = AacDecoder::new(&asc, rng.next(), rng.next() as u16);
    }
}

/// Two seconds of tones, sweeps, bursts and noise by the reference encoder of
/// 3GPP TS 26.410: stereo at 48 kbit/s with band replication, and one channel
/// at 32 kbit/s that becomes two.
const HE_AAC: &[u8] = include_bytes!("testdata/he-aac.aac");
const HE_AAC_V2: &[u8] = include_bytes!("testdata/he-aac-v2.aac");

/// The frames of an HE-AAC file, all of one format.
fn doubled(dec: &mut AacDecoder, data: &[u8]) -> Vec<f32> {
    let mut samples = Vec::new();
    for packet in adts_frames(data) {
        for f in dec.decode(packet, 0.0).unwrap() {
            assert_eq!((f.sample_rate, f.channels), (48_000, 2));
            assert_eq!(f.samples.len(), 2 * 2048);
            samples.extend_from_slice(&f.samples);
        }
        assert!(!dec.concealed());
    }
    samples
}

#[test]
fn he_aac_matches_ffmpeg() {
    let scratch = Scratch::new("he-aac");
    for (name, data) in [("v1.aac", HE_AAC), ("v2.aac", HE_AAC_V2)] {
        let ours = doubled(&mut AacDecoder::new(&[], 0, 0).unwrap(), data);
        // Above the core's 12 kHz there is sound, and it is no mirror of it.
        let high: f32 = ours
            .chunks_exact(2)
            .map(|s| s[0])
            .collect::<Vec<_>>()
            .windows(3)
            .map(|w| (w[0] - 2.0 * w[1] + w[2]).powi(2))
            .sum();
        assert!(high > 1.0, "{name}: {high}");
        if !have_ffmpeg() {
            continue;
        }
        let path = scratch.0.join(name);
        std::fs::write(&path, data).unwrap();
        let ratios = snr(&reference(&path), &ours, 2);
        println!("{name}: {ratios:.1?} dB");
        // Pure tones leave the predictors of the copied bands little to go
        // by: decoders differ there by about 40 dB.
        assert!(ratios.iter().all(|&r| r > 35.0), "{name}: {ratios:?}");
    }
}

#[test]
fn he_aac_goes_on_after_a_seek() {
    for data in [HE_AAC, HE_AAC_V2] {
        let whole = doubled(&mut AacDecoder::new(&[], 0, 0).unwrap(), data);
        let frames = adts_frames(data);
        let mut dec = AacDecoder::new(&[], 0, 0).unwrap();
        doubled(&mut dec, &frames[..9].concat());
        dec.reset();
        let after = doubled(&mut dec, &frames[4..].concat());
        // Its header is known, so all is as before once levels were said
        // without a frame to count from: the encoder does so twice a second.
        // (But for the noise, which starts elsewhere.)
        let from = 4 * 2 * 2048;
        assert_eq!(after.len(), whole.len() - from);
        let settled = 26 * 2 * 2048 - from;
        // A tone at 11 kHz counts 0.99 here, one at 1 kHz 0.0001.
        let treble = |s: &[f32]| -> f32 {
            s.windows(5)
                .map(|w| ((w[0] - 2.0 * w[2] + w[4]) / 4.0).powi(2))
                .sum()
        };
        let (before, now) = (treble(&whole[from + settled..]), treble(&after[settled..]));
        println!("{before} before, {now} now");
        assert!(before > 0.1 && (now / before - 1.0).abs() < 0.2);
    }
}

/// The payload of the upper bands damaged, the core whole: that plays on.
#[test]
fn damaged_upper_bands_leave_the_core_alone() {
    let mut rng = Rng(11);
    for data in [HE_AAC, HE_AAC_V2] {
        for _ in 0..12 {
            let mut dec = AacDecoder::new(&[], 0, 0).unwrap();
            for (i, frame) in adts_frames(data).iter().enumerate() {
                let mut frame = frame.to_vec();
                // (The replicated bands' data comes last.)
                let at = frame.len() - 1 - rng.below(frame.len() / 3);
                if i > 0 {
                    frame[at] ^= 1 << rng.below(8);
                }
                for f in dec.decode(&frame, 0.0).unwrap() {
                    assert_eq!(f.sample_rate, 48_000);
                    let most = f.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
                    assert!(most.is_finite() && most < 200.0, "{most}");
                }
            }
        }
    }
}
