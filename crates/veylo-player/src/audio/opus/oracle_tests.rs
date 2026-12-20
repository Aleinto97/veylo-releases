//! Checks against the reference decoder: libopus (loaded at test time
//! only, skipped when the host has none) encodes test signals in every
//! mode, bandwidth and frame size; our decoder must reproduce libopus's
//! decoded output (SNR printed per case) and its final range-coder state on
//! every packet (bit-exact entropy decoding). Also: mode switches with
//! redundant frames, losses, 5.1 multistream, random/corrupt packets and a
//! speed measurement.

use std::ffi::{c_int, c_uchar, c_void};

use super::stream::{StreamDecoder, MAX_PACKET_SAMPLES};
use super::{vorbis_to_wave, OpusDecoder};

const APPLICATION_VOIP: c_int = 2048;
const APPLICATION_AUDIO: c_int = 2049;
const SET_BITRATE: c_int = 4002;
const SET_BANDWIDTH: c_int = 4008;
const SET_COMPLEXITY: c_int = 4010;
const SET_SIGNAL: c_int = 4024;
const SET_FORCE_CHANNELS: c_int = 4022;
const GET_FINAL_RANGE: c_int = 4031;
const SET_FORCE_MODE: c_int = 11002;
const SIGNAL_VOICE: c_int = 3001;
const SIGNAL_MUSIC: c_int = 3002;
const AUTO: c_int = -1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Force {
    Auto,
    Silk,
    Hybrid,
    Celt,
}

impl Force {
    fn ctl(self) -> c_int {
        match self {
            Force::Auto => AUTO,
            Force::Silk => 1000,
            Force::Hybrid => 1001,
            Force::Celt => 1002,
        }
    }
}

type EncCreate = unsafe extern "C" fn(i32, c_int, c_int, *mut c_int) -> *mut c_void;
type Ctl = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
type EncodeFloat = unsafe extern "C" fn(*mut c_void, *const f32, c_int, *mut c_uchar, i32) -> i32;
type DecCreate = unsafe extern "C" fn(i32, c_int, *mut c_int) -> *mut c_void;
type DecodeFloat =
    unsafe extern "C" fn(*mut c_void, *const c_uchar, i32, *mut f32, c_int, c_int) -> c_int;
type Destroy = unsafe extern "C" fn(*mut c_void);
type MsSurroundCreate = unsafe extern "C" fn(
    i32,
    c_int,
    c_int,
    *mut c_int,
    *mut c_int,
    *mut c_uchar,
    c_int,
    *mut c_int,
) -> *mut c_void;
type MsDecCreate =
    unsafe extern "C" fn(i32, c_int, c_int, c_int, *const c_uchar, *mut c_int) -> *mut c_void;

struct Lib {
    enc_create: EncCreate,
    enc_ctl: Ctl,
    encode: EncodeFloat,
    enc_destroy: Destroy,
    dec_create: DecCreate,
    dec_ctl: Ctl,
    decode: DecodeFloat,
    dec_destroy: Destroy,
    ms_enc_create: MsSurroundCreate,
    ms_enc_ctl: Ctl,
    ms_encode: EncodeFloat,
    ms_enc_destroy: Destroy,
    ms_dec_create: MsDecCreate,
    ms_decode: DecodeFloat,
    ms_dec_destroy: Destroy,
    _lib: libloading::Library,
}

fn lib() -> Option<&'static Lib> {
    static LIB: std::sync::OnceLock<Option<Lib>> = std::sync::OnceLock::new();
    LIB.get_or_init(|| {
        // SAFETY: loading the system libopus; every symbol below is cast to
        // its exact `<opus/opus.h>` / `<opus/opus_multistream.h>` type.
        unsafe {
            let lib = ["libopus.so.0", "libopus.0.dylib", "opus.dll"]
                .iter()
                .find_map(|n| libloading::Library::new(*n).ok())?;
            Some(Lib {
                enc_create: *lib.get(b"opus_encoder_create\0").ok()?,
                enc_ctl: *lib.get(b"opus_encoder_ctl\0").ok()?,
                encode: *lib.get(b"opus_encode_float\0").ok()?,
                enc_destroy: *lib.get(b"opus_encoder_destroy\0").ok()?,
                dec_create: *lib.get(b"opus_decoder_create\0").ok()?,
                dec_ctl: *lib.get(b"opus_decoder_ctl\0").ok()?,
                decode: *lib.get(b"opus_decode_float\0").ok()?,
                dec_destroy: *lib.get(b"opus_decoder_destroy\0").ok()?,
                ms_enc_create: *lib
                    .get(b"opus_multistream_surround_encoder_create\0")
                    .ok()?,
                ms_enc_ctl: *lib.get(b"opus_multistream_encoder_ctl\0").ok()?,
                ms_encode: *lib.get(b"opus_multistream_encode_float\0").ok()?,
                ms_enc_destroy: *lib.get(b"opus_multistream_encoder_destroy\0").ok()?,
                ms_dec_create: *lib.get(b"opus_multistream_decoder_create\0").ok()?,
                ms_decode: *lib.get(b"opus_multistream_decode_float\0").ok()?,
                ms_dec_destroy: *lib.get(b"opus_multistream_decoder_destroy\0").ok()?,
                _lib: lib,
            })
        }
    })
    .as_ref()
}

/// Deterministic test material at 48 kHz: a sine sweep, noise, a
/// speech-like harmonic signal with pauses, and (for stereo) a different
/// mix per side.
fn signal(seconds: f32, channels: usize, seed: u32) -> Vec<f32> {
    let n = (48_000.0 * seconds) as usize;
    let mut out = vec![0.0f32; n * channels];
    let mut rng = seed;
    let mut noise = move || {
        rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (rng >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
    };
    let mut phase = [0f64; 8];
    let mut lp = 0f32;
    for i in 0..n {
        let t = i as f64 / 48_000.0;
        let seg = (t * 2.0) as usize % 4;
        // Sweep 40 Hz -> 18 kHz over each second.
        let f = 40.0 * (450f64).powf(t.fract());
        phase[0] += 2.0 * std::f64::consts::PI * f / 48_000.0;
        let sweep = 0.4 * phase[0].sin() as f32;
        // Speech-like: f0 100-220 Hz, harmonics shaped by two formants,
        // syllables at 4 Hz, a pause every 1.5 s.
        let f0 = 160.0 + 60.0 * (2.0 * std::f64::consts::PI * 0.7 * t).sin();
        phase[1] += 2.0 * std::f64::consts::PI * f0 / 48_000.0;
        let mut voice = 0.0f64;
        for h in 1..30 {
            let fh = f0 * h as f64;
            let formant = (-((fh - 700.0) / 300.0).powi(2)).exp()
                + 0.6 * (-((fh - 2200.0) / 500.0).powi(2)).exp()
                + 0.05;
            voice += formant * (phase[1] * h as f64).sin() / h as f64;
        }
        let syllable = (0.5 + 0.5 * (2.0 * std::f64::consts::PI * 4.0 * t).sin()).powi(2);
        let pause = if t % 1.5 > 1.3 { 0.0 } else { 1.0 };
        let voice = (0.5 * voice * syllable * pause) as f32;
        let white = noise();
        lp = 0.9 * lp + 0.1 * white;
        let noisy = 0.25 * white + 0.5 * lp;
        let (a, b) = match seg {
            0 => (sweep, voice),
            1 => (voice, noisy),
            2 => (noisy + 0.3 * voice, sweep),
            _ => (0.5 * (sweep + voice), 0.5 * (voice + noisy)),
        };
        if channels == 1 {
            out[i] = a;
        } else {
            out[2 * i] = a;
            out[2 * i + 1] = 0.6 * b + 0.4 * a;
        }
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct Case {
    name: &'static str,
    force: Force,
    /// `OPUS_BANDWIDTH_*` or `AUTO`.
    bandwidth: c_int,
    /// Samples per frame at 48 kHz.
    frame: usize,
    channels: usize,
    bitrate: c_int,
    voice: bool,
}

/// Encode `pcm` with libopus; each packet comes with the per-packet
/// parameter changes `schedule` makes (packet index -> (force, bitrate)).
fn encode(
    lib: &Lib,
    case: &Case,
    pcm: &[f32],
    schedule: &dyn Fn(usize) -> Option<(Force, c_int, c_int)>,
) -> Vec<Vec<u8>> {
    let ch = case.channels;
    let mut err = 0;
    let app = if case.voice {
        APPLICATION_VOIP
    } else {
        APPLICATION_AUDIO
    };
    // SAFETY: valid arguments; the encoder is destroyed below.
    let enc = unsafe { (lib.enc_create)(48_000, ch as c_int, app, &mut err) };
    assert!(!enc.is_null() && err == 0, "encoder: {err}");
    // SAFETY: integer CTLs on a live encoder.
    unsafe {
        (lib.enc_ctl)(enc, SET_BITRATE, case.bitrate);
        (lib.enc_ctl)(enc, SET_BANDWIDTH, case.bandwidth);
        (lib.enc_ctl)(enc, SET_COMPLEXITY, 10 as c_int);
        (lib.enc_ctl)(
            enc,
            SET_SIGNAL,
            if case.voice {
                SIGNAL_VOICE
            } else {
                SIGNAL_MUSIC
            },
        );
        (lib.enc_ctl)(enc, SET_FORCE_MODE, case.force.ctl());
        if ch == 2 {
            (lib.enc_ctl)(enc, SET_FORCE_CHANNELS, AUTO);
        }
    }
    let mut packets = Vec::new();
    let mut buf = vec![0u8; 4000];
    for (k, chunk) in pcm.chunks_exact(case.frame * ch).enumerate() {
        if let Some((force, bitrate, bandwidth)) = schedule(k) {
            // SAFETY: integer CTLs on a live encoder.
            unsafe {
                (lib.enc_ctl)(enc, SET_FORCE_MODE, force.ctl());
                (lib.enc_ctl)(enc, SET_BITRATE, bitrate);
                (lib.enc_ctl)(enc, SET_BANDWIDTH, bandwidth);
            }
        }
        // SAFETY: `chunk` holds one frame; `buf` is 4000 bytes.
        let n = unsafe {
            (lib.encode)(
                enc,
                chunk.as_ptr(),
                case.frame as c_int,
                buf.as_mut_ptr(),
                buf.len() as i32,
            )
        };
        assert!(n > 0, "encode: {n}");
        packets.push(buf[..n as usize].to_vec());
    }
    // SAFETY: created above, destroyed once.
    unsafe { (lib.enc_destroy)(enc) };
    packets
}

/// Decode with libopus: the samples and each packet's final range
/// (`None` entries are losses).
fn reference_decode(
    lib: &Lib,
    channels: usize,
    packets: &[Option<Vec<u8>>],
    frame: usize,
) -> (Vec<f32>, Vec<u32>) {
    let mut err = 0;
    // SAFETY: valid arguments; destroyed below.
    let dec = unsafe { (lib.dec_create)(48_000, channels as c_int, &mut err) };
    assert!(!dec.is_null() && err == 0);
    let mut out = Vec::new();
    let mut ranges = Vec::new();
    let mut pcm = vec![0f32; MAX_PACKET_SAMPLES * channels];
    for p in packets {
        // SAFETY: `pcm` holds MAX_PACKET_SAMPLES frames.
        let n = unsafe {
            match p {
                Some(p) => (lib.decode)(
                    dec,
                    p.as_ptr(),
                    p.len() as i32,
                    pcm.as_mut_ptr(),
                    MAX_PACKET_SAMPLES as c_int,
                    0,
                ),
                None => (lib.decode)(
                    dec,
                    std::ptr::null(),
                    0,
                    pcm.as_mut_ptr(),
                    frame as c_int,
                    0,
                ),
            }
        };
        assert!(n > 0, "libopus decode: {n}");
        out.extend_from_slice(&pcm[..n as usize * channels]);
        let mut rng = 0u32;
        // SAFETY: GET_FINAL_RANGE writes one u32.
        unsafe { (lib.dec_ctl)(dec, GET_FINAL_RANGE, &mut rng as *mut u32) };
        ranges.push(rng);
    }
    // SAFETY: created above, destroyed once.
    unsafe { (lib.dec_destroy)(dec) };
    (out, ranges)
}

fn our_decode(channels: usize, packets: &[Option<Vec<u8>>], frame: usize) -> (Vec<f32>, Vec<u32>) {
    let mut dec = StreamDecoder::new(channels);
    let mut out = Vec::new();
    let mut ranges = Vec::new();
    let mut pcm = vec![0f32; MAX_PACKET_SAMPLES * channels];
    for p in packets {
        let n = match p {
            Some(p) => dec.decode(p, false, &mut pcm).expect("our decode").0,
            None => dec.decode_lost(&mut pcm, frame).unwrap(),
        };
        out.extend_from_slice(&pcm[..n * channels]);
        ranges.push(dec.final_range());
    }
    (out, ranges)
}

/// SNR of `ours` against `reference` in dB (infinite when identical) and
/// the largest absolute difference.
fn snr(reference: &[f32], ours: &[f32]) -> (f64, f32) {
    assert_eq!(reference.len(), ours.len());
    let mut sig = 0f64;
    let mut err = 0f64;
    let mut max = 0f32;
    for (&r, &o) in reference.iter().zip(ours) {
        assert!(o.is_finite());
        sig += f64::from(r) * f64::from(r);
        let d = r - o;
        err += f64::from(d) * f64::from(d);
        max = max.max(d.abs());
    }
    if err == 0.0 {
        (f64::INFINITY, 0.0)
    } else {
        (10.0 * (sig / err).log10(), max)
    }
}

fn toc_modes(packets: &[Option<Vec<u8>>]) -> String {
    let mut s = [0usize; 3];
    let mut switches = 0;
    let mut prev = None;
    for p in packets.iter().flatten() {
        let m = super::packet::toc_mode(p[0]);
        s[m as usize] += 1;
        switches += usize::from(prev.is_some_and(|q| q != m));
        prev = Some(m);
    }
    format!(
        "silk {} hybrid {} celt {}, {switches} switches",
        s[0], s[1], s[2]
    )
}

/// Run one case: returns the SNR.
fn run_case(
    lib: &Lib,
    case: &Case,
    schedule: &dyn Fn(usize) -> Option<(Force, c_int, c_int)>,
    lose: &dyn Fn(usize) -> bool,
) -> f64 {
    let pcm = signal(2.0, case.channels, 0x5EED ^ case.frame as u32);
    let packets: Vec<Option<Vec<u8>>> = encode(lib, case, &pcm, schedule)
        .into_iter()
        .enumerate()
        .map(|(i, p)| (!lose(i)).then_some(p))
        .collect();
    let (want, want_rng) = reference_decode(lib, case.channels, &packets, case.frame);
    let (got, got_rng) = our_decode(case.channels, &packets, case.frame);
    let mismatched: Vec<usize> = (0..packets.len())
        .filter(|&i| packets[i].is_some() && want_rng[i] != got_rng[i])
        .collect();
    let (db, max) = snr(&want, &got);
    println!(
        "{:<34} {:>3} pkts ({}) SNR {:>7.1} dB max diff {:.2e}, range mismatches {}",
        case.name,
        packets.len(),
        toc_modes(&packets),
        db,
        max,
        mismatched.len()
    );
    assert!(
        mismatched.is_empty(),
        "{}: final range differs at packets {:?}",
        case.name,
        &mismatched[..mismatched.len().min(10)]
    );
    db
}

const NB: c_int = 1101;
const MB: c_int = 1102;
const WB: c_int = 1103;
const SWB: c_int = 1104;
const FB: c_int = 1105;

fn case(
    name: &'static str,
    force: Force,
    bandwidth: c_int,
    ms10: usize,
    channels: usize,
    bitrate: c_int,
    voice: bool,
) -> Case {
    Case {
        name,
        force,
        bandwidth,
        frame: ms10 * 48 / 10,
        channels,
        bitrate,
        voice,
    }
}

#[test]
fn matches_libopus_in_every_mode() {
    let Some(lib) = lib() else {
        eprintln!("libopus not found: skipping the reference comparison");
        return;
    };
    let none = |_| None;
    let keep = |_| false;
    // (case, minimum SNR in dB).
    let cases = [
        // SILK-only: fixed point, expected bit-exact.
        (
            case("silk NB 10ms mono", Force::Silk, NB, 100, 1, 12_000, true),
            200.0,
        ),
        (
            case("silk MB 20ms mono", Force::Silk, MB, 200, 1, 16_000, true),
            200.0,
        ),
        (
            case("silk WB 20ms mono", Force::Silk, WB, 200, 1, 24_000, true),
            200.0,
        ),
        (
            case("silk WB 40ms stereo", Force::Silk, WB, 400, 2, 32_000, true),
            200.0,
        ),
        (
            case("silk NB 60ms stereo", Force::Silk, NB, 600, 2, 16_000, true),
            200.0,
        ),
        (
            case("silk WB 60ms mono", Force::Silk, WB, 600, 1, 20_000, true),
            200.0,
        ),
        // Hybrid.
        (
            case(
                "hybrid SWB 10ms mono",
                Force::Hybrid,
                SWB,
                100,
                1,
                32_000,
                true,
            ),
            80.0,
        ),
        (
            case(
                "hybrid FB 20ms mono",
                Force::Hybrid,
                FB,
                200,
                1,
                40_000,
                false,
            ),
            80.0,
        ),
        (
            case(
                "hybrid FB 20ms stereo",
                Force::Hybrid,
                FB,
                200,
                2,
                48_000,
                false,
            ),
            80.0,
        ),
        (
            case(
                "hybrid SWB 20ms stereo",
                Force::Hybrid,
                SWB,
                200,
                2,
                36_000,
                true,
            ),
            80.0,
        ),
        // CELT-only.
        (
            case("celt FB 2.5ms mono", Force::Celt, FB, 25, 1, 96_000, false),
            80.0,
        ),
        (
            case("celt FB 5ms stereo", Force::Celt, FB, 50, 2, 128_000, false),
            80.0,
        ),
        (
            case(
                "celt FB 10ms stereo",
                Force::Celt,
                FB,
                100,
                2,
                96_000,
                false,
            ),
            80.0,
        ),
        (
            case("celt FB 20ms mono", Force::Celt, FB, 200, 1, 64_000, false),
            80.0,
        ),
        (
            case(
                "celt FB 20ms stereo",
                Force::Celt,
                FB,
                200,
                2,
                128_000,
                false,
            ),
            80.0,
        ),
        (
            case(
                "celt FB 20ms stereo 24k",
                Force::Celt,
                FB,
                200,
                2,
                24_000,
                false,
            ),
            80.0,
        ),
        (
            case(
                "celt FB 20ms stereo 510k",
                Force::Celt,
                FB,
                200,
                2,
                510_000,
                false,
            ),
            80.0,
        ),
        (
            case("celt NB 20ms mono", Force::Celt, NB, 200, 1, 32_000, false),
            80.0,
        ),
        (
            case(
                "celt WB 10ms stereo",
                Force::Celt,
                WB,
                100,
                2,
                48_000,
                false,
            ),
            80.0,
        ),
        (
            case("celt SWB 5ms mono", Force::Celt, SWB, 50, 1, 48_000, false),
            80.0,
        ),
        (
            case(
                "celt FB 60ms stereo (3x20)",
                Force::Celt,
                FB,
                600,
                2,
                96_000,
                false,
            ),
            80.0,
        ),
        // Encoder's own choice (multi-frame packets for 40/60 ms).
        (
            case(
                "auto 40ms stereo voice",
                Force::Auto,
                AUTO,
                400,
                2,
                20_000,
                true,
            ),
            80.0,
        ),
        (
            case(
                "auto 20ms mono music",
                Force::Auto,
                AUTO,
                200,
                1,
                64_000,
                false,
            ),
            80.0,
        ),
    ];
    let mut worst = f64::INFINITY;
    for (c, min) in cases {
        let db = run_case(lib, &c, &none, &keep);
        assert!(db >= min, "{}: SNR {db:.1} dB < {min}", c.name);
        worst = worst.min(db);
    }
    println!("worst SNR {worst:.1} dB");
}

#[test]
fn matches_libopus_across_mode_switches() {
    let Some(lib) = lib() else {
        return;
    };
    // Every 12 packets: a different forced mode and bitrate, so the encoder
    // emits SILK<->CELT redundancy and hybrid<->SILK fades.
    let modes = [
        (Force::Silk, 16_000, WB),
        (Force::Celt, 64_000, FB),
        (Force::Hybrid, 32_000, FB),
        (Force::Celt, 96_000, FB),
        (Force::Silk, 12_000, NB),
        (Force::Hybrid, 40_000, SWB),
        (Force::Silk, 20_000, MB),
        (Force::Celt, 32_000, WB),
        (Force::Hybrid, 24_000, SWB),
        (Force::Silk, 16_000, WB),
        (Force::Auto, 10_000, AUTO),
        (Force::Auto, 128_000, AUTO),
    ];
    let schedule = |k: usize| k.is_multiple_of(7).then(|| modes[(k / 7) % modes.len()]);
    for (name, channels, voice) in [("switching mono", 1, false), ("switching stereo", 2, true)] {
        let c = case(name, Force::Auto, AUTO, 200, channels, 32_000, voice);
        let db = run_case(lib, &c, &schedule, &|_| false);
        assert!(db >= 60.0, "{name}: SNR {db:.1} dB");
    }
    let c = case("switching 10ms", Force::Auto, AUTO, 100, 2, 32_000, false);
    let db = run_case(lib, &c, &schedule, &|_| false);
    assert!(db >= 60.0, "SNR {db:.1} dB");
}

#[test]
fn losses_are_concealed_and_decoding_recovers() {
    let Some(lib) = lib() else {
        return;
    };
    // Losses of single packets and bursts. The concealment differs from
    // libopus's pitch-based one by design, so only the bitstream (final
    // range of every received packet) and sanity are compared.
    let lose = |i: usize| i % 17 == 5 || (40..44).contains(&i) || i.is_multiple_of(23);
    for c in [
        case(
            "loss celt 20ms stereo",
            Force::Celt,
            FB,
            200,
            2,
            96_000,
            false,
        ),
        case("loss celt 5ms mono", Force::Celt, FB, 50, 1, 64_000, false),
        case("loss silk 20ms mono", Force::Silk, WB, 200, 1, 20_000, true),
        case(
            "loss hybrid 20ms stereo",
            Force::Hybrid,
            FB,
            200,
            2,
            40_000,
            true,
        ),
        case(
            "loss auto 20ms stereo",
            Force::Auto,
            AUTO,
            200,
            2,
            48_000,
            false,
        ),
    ] {
        run_case(lib, &c, &|_| None, &lose);
    }
}

/// An `OpusHead` for a multistream layout.
fn opus_head(
    channels: u8,
    family: u8,
    streams: u8,
    coupled: u8,
    mapping: &[u8],
    pre_skip: u16,
    gain_q8: i16,
) -> Vec<u8> {
    let mut v = b"OpusHead".to_vec();
    v.push(1);
    v.push(channels);
    v.extend(pre_skip.to_le_bytes());
    v.extend(48_000u32.to_le_bytes());
    v.extend(gain_q8.to_le_bytes());
    v.push(family);
    if family != 0 {
        v.push(streams);
        v.push(coupled);
        v.extend_from_slice(mapping);
    }
    v
}

struct Surround {
    packets: Vec<Vec<u8>>,
    streams: u8,
    coupled: u8,
    mapping: Vec<u8>,
}

fn encode_surround(
    lib: &Lib,
    channels: usize,
    bitrate: c_int,
    seconds: f32,
) -> (Vec<f32>, Surround) {
    let mut streams: c_int = 0;
    let mut coupled: c_int = 0;
    let mut mapping = [0u8; 8];
    let mut err = 0;
    // SAFETY: valid arguments; `mapping` holds `channels` entries.
    let enc = unsafe {
        (lib.ms_enc_create)(
            48_000,
            channels as c_int,
            1,
            &mut streams,
            &mut coupled,
            mapping.as_mut_ptr(),
            APPLICATION_AUDIO,
            &mut err,
        )
    };
    assert!(!enc.is_null() && err == 0, "surround encoder: {err}");
    // SAFETY: integer CTL on a live encoder.
    unsafe { (lib.ms_enc_ctl)(enc, SET_BITRATE, bitrate) };
    // Six different signals.
    let mono: Vec<Vec<f32>> = (0..channels)
        .map(|c| signal(seconds, 1, 77 + c as u32 * 13))
        .collect();
    let n = mono[0].len();
    let mut pcm = vec![0f32; n * channels];
    for i in 0..n {
        for c in 0..channels {
            pcm[i * channels + c] = mono[c][(i + c * 4801) % n] * (0.4 + 0.1 * c as f32);
        }
    }
    let mut packets = Vec::new();
    let mut buf = vec![0u8; 8000];
    for chunk in pcm.chunks_exact(960 * channels) {
        // SAFETY: one 20 ms frame in, `buf` has room.
        let len = unsafe {
            (lib.ms_encode)(enc, chunk.as_ptr(), 960, buf.as_mut_ptr(), buf.len() as i32)
        };
        assert!(len > 0, "ms encode: {len}");
        packets.push(buf[..len as usize].to_vec());
    }
    // SAFETY: created above, destroyed once.
    unsafe { (lib.ms_enc_destroy)(enc) };
    let surround = Surround {
        packets,
        streams: streams as u8,
        coupled: coupled as u8,
        mapping: mapping[..channels].to_vec(),
    };
    (pcm, surround)
}

#[test]
fn surround_matches_libopus_multistream() {
    let Some(lib) = lib() else {
        return;
    };
    for (channels, bitrate) in [(6usize, 256_000), (8, 320_000), (3, 96_000)] {
        let (_, s) = encode_surround(lib, channels, bitrate, 2.0);
        // Reference: libopus multistream decoder, Vorbis order.
        let mut err = 0;
        // SAFETY: the layout the encoder reported.
        let dec = unsafe {
            (lib.ms_dec_create)(
                48_000,
                channels as c_int,
                c_int::from(s.streams),
                c_int::from(s.coupled),
                s.mapping.as_ptr(),
                &mut err,
            )
        };
        assert!(!dec.is_null() && err == 0);
        let mut want = Vec::new();
        let mut pcm = vec![0f32; MAX_PACKET_SAMPLES * channels];
        for p in &s.packets {
            // SAFETY: `pcm` holds MAX_PACKET_SAMPLES frames.
            let n = unsafe {
                (lib.ms_decode)(
                    dec,
                    p.as_ptr(),
                    p.len() as i32,
                    pcm.as_mut_ptr(),
                    MAX_PACKET_SAMPLES as c_int,
                    0,
                )
            };
            assert!(n > 0);
            want.extend_from_slice(&pcm[..n as usize * channels]);
        }
        // SAFETY: created above, destroyed once.
        unsafe { (lib.ms_dec_destroy)(dec) };
        // Ours, through the public API with pre-skip 0 and no gain, then
        // back from WAVE to Vorbis order.
        let head = opus_head(channels as u8, 1, s.streams, s.coupled, &s.mapping, 0, 0);
        let mut ours = OpusDecoder::new(&head, channels as u16).unwrap();
        let order = vorbis_to_wave(channels).unwrap();
        let mut got = Vec::new();
        for p in &s.packets {
            for f in ours.decode(p, 0.0).unwrap() {
                assert_eq!(usize::from(f.channels), channels);
                for frame in f.samples.chunks_exact(channels) {
                    let mut v = [0f32; 8];
                    for (wave, &vorbis) in order.iter().enumerate() {
                        v[vorbis] = frame[wave];
                    }
                    got.extend_from_slice(&v[..channels]);
                }
            }
        }
        let (db, max) = snr(&want, &got);
        println!(
            "surround {channels}.x ({} streams, {} coupled) {} pkts: SNR {db:.1} dB, max diff {max:.2e}",
            s.streams,
            s.coupled,
            s.packets.len()
        );
        assert!(db >= 80.0, "{channels} channels: SNR {db:.1} dB");
    }
}

#[test]
fn pre_skip_and_gain_apply_once() {
    let Some(lib) = lib() else {
        return;
    };
    let c = case("gain", Force::Celt, FB, 200, 2, 96_000, false);
    let pcm = signal(0.5, 2, 9);
    let packets = encode(lib, &c, &pcm, &|_| None);
    let plain = opus_head(2, 0, 1, 1, &[], 0, 0);
    // 312 samples of pre-skip, +6 dB.
    let skipped = opus_head(2, 0, 1, 1, &[], 312, 6 * 256);
    let decode_all = |head: &[u8]| -> (Vec<f32>, usize) {
        let mut d = OpusDecoder::new(head, 2).unwrap();
        let mut v = Vec::new();
        for p in &packets {
            for f in d.decode(p, 0.0).unwrap() {
                v.extend(f.samples);
            }
        }
        // After a reset the pre-skip applies again.
        d.reset();
        let again = d
            .decode(&packets[0], 0.0)
            .unwrap()
            .iter()
            .map(|f| f.samples.len())
            .sum();
        (v, again)
    };
    let (a, a_first) = decode_all(&plain);
    let (b, b_first) = decode_all(&skipped);
    assert_eq!(a.len(), b.len() + 312 * 2);
    assert_eq!((a_first, b_first), (960 * 2, (960 - 312) * 2));
    let g = 10f32.powf(6.0 / 20.0);
    for (x, y) in a[312 * 2..].iter().zip(&b) {
        assert!(
            (x * g - y).abs() <= 1e-6 * (1.0 + x.abs()),
            "{x} * {g} != {y}"
        );
    }
}

/// Random, truncated and bit-flipped packets must never panic, allocate
/// without bound or produce non-finite samples.
#[test]
fn hostile_packets_never_panic() {
    let mut seed = 0x00DE_C0DE_u32;
    let mut next = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed
    };
    // Real packets to mutate, when libopus is around; otherwise TOCs alone.
    let mut corpus: Vec<Vec<u8>> = Vec::new();
    if let Some(lib) = lib() {
        for c in [
            case("", Force::Silk, WB, 200, 2, 24_000, true),
            case("", Force::Hybrid, FB, 200, 2, 40_000, true),
            case("", Force::Celt, FB, 100, 2, 96_000, false),
            case("", Force::Auto, AUTO, 600, 1, 16_000, true),
        ] {
            let pcm = signal(0.3, c.channels, 5);
            corpus.extend(encode(lib, &c, &pcm, &|_| None));
        }
    }
    let surround = opus_head(6, 1, 4, 2, &[0, 4, 1, 2, 3, 5], 0, 0);
    let mut decoders = [
        OpusDecoder::new(&[], 1).unwrap(),
        OpusDecoder::new(&[], 2).unwrap(),
        OpusDecoder::new(&surround, 6).unwrap(),
    ];
    let mut buf = Vec::with_capacity(1500);
    for iter in 0..30_000 {
        buf.clear();
        let kind = next() % 4;
        if kind == 0 || corpus.is_empty() {
            let len = (next() % 64) as usize;
            buf.extend((0..len).map(|_| (next() >> 24) as u8));
        } else {
            let src = &corpus[next() as usize % corpus.len()];
            buf.extend_from_slice(src);
            match kind {
                1 => buf.truncate(next() as usize % (src.len() + 1)),
                2 => {
                    for _ in 0..1 + next() % 8 {
                        let i = next() as usize % buf.len();
                        buf[i] ^= 1 << (next() % 8);
                    }
                }
                _ => {
                    // Keep the TOC, scramble the rest.
                    for b in buf.iter_mut().skip(1) {
                        *b = (next() >> 24) as u8;
                    }
                }
            }
        }
        let d = &mut decoders[iter % 3];
        let frames = d.decode(&buf, 0.0).unwrap();
        for f in frames {
            assert!(f.samples.len() <= MAX_PACKET_SAMPLES * usize::from(f.channels));
            assert!(f.samples.iter().all(|s| s.is_finite()), "non-finite output");
        }
        if next() % 500 == 0 {
            d.reset();
        }
    }
}

/// Decoding speed of 5.1 (CELT, 20 ms) in multiples of real time.
#[test]
fn surround_decoding_speed() {
    let Some(lib) = lib() else {
        return;
    };
    let seconds = if cfg!(debug_assertions) { 2.0 } else { 20.0 };
    let (_, s) = encode_surround(lib, 6, 256_000, seconds);
    let head = opus_head(6, 1, s.streams, s.coupled, &s.mapping, 0, 0);
    let mut d = OpusDecoder::new(&head, 6).unwrap();
    let start = std::time::Instant::now();
    let mut samples = 0usize;
    for p in &s.packets {
        for f in d.decode(p, 0.0).unwrap() {
            samples += f.samples.len() / 6;
        }
    }
    let secs = start.elapsed().as_secs_f64();
    let audio = samples as f64 / 48_000.0;
    // The same packets through libopus, for scale.
    let mut err = 0;
    // SAFETY: the layout the encoder reported.
    let dec = unsafe {
        (lib.ms_dec_create)(
            48_000,
            6,
            c_int::from(s.streams),
            c_int::from(s.coupled),
            s.mapping.as_ptr(),
            &mut err,
        )
    };
    assert!(!dec.is_null() && err == 0);
    let mut pcm = vec![0f32; MAX_PACKET_SAMPLES * 6];
    let start = std::time::Instant::now();
    for p in &s.packets {
        // SAFETY: `pcm` holds MAX_PACKET_SAMPLES frames.
        unsafe {
            (lib.ms_decode)(
                dec,
                p.as_ptr(),
                p.len() as i32,
                pcm.as_mut_ptr(),
                MAX_PACKET_SAMPLES as c_int,
                0,
            )
        };
    }
    let reference = start.elapsed().as_secs_f64();
    // SAFETY: created above, destroyed once.
    unsafe { (lib.ms_dec_destroy)(dec) };
    println!(
        "5.1 Opus 256 kb/s: {audio:.1} s decoded in {secs:.3} s = {:.1}x real time ({} build); libopus {:.1}x",
        audio / secs,
        if cfg!(debug_assertions) { "debug" } else { "release" },
        audio / reference,
    );
}
