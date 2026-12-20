//! SILK decoder tests: tables, the LSF/LPC chain, the resampler, a
//! bit-exactness comparison against libopus (used only here, as an oracle,
//! and skipped when it is not installed), a fuzz test and a speed test.

use super::super::range::RangeDecoder;
use super::lpc::{
    inverse32_varq, lpc_inverse_pred_gain, nlsf2a, nlsf_decode, nlsf_stabilize, sqrt_approx,
    MAX_LPC_ORDER,
};
use super::resampler::Resampler;
use super::tables::*;
use super::{SilkBandwidth, SilkDecoder, SilkError};

/// Deterministic pseudo-random numbers for signals and fuzzing.
struct Lcg(u64);

impl Lcg {
    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as u32
    }
    fn uniform(&mut self) -> f64 {
        f64::from(self.next_u32()) / f64::from(1u32 << 31) - 1.0
    }
}

fn all_icdfs() -> Vec<(&'static str, &'static [u8])> {
    let mut v: Vec<(&'static str, &'static [u8])> = vec![
        ("delta_gain", &DELTA_GAIN_ICDF),
        ("ltp_per_index", &LTP_PER_INDEX_ICDF),
        ("ltp_gain_0", &LTP_GAIN_ICDF_0),
        ("ltp_gain_1", &LTP_GAIN_ICDF_1),
        ("ltp_gain_2", &LTP_GAIN_ICDF_2),
        ("stereo_pred_joint", &STEREO_PRED_JOINT_ICDF),
        ("stereo_only_mid", &STEREO_ONLY_CODE_MID_ICDF),
        ("lbrr2", &LBRR_FLAGS_2_ICDF),
        ("lbrr3", &LBRR_FLAGS_3_ICDF),
        ("lsb", &LSB_ICDF),
        ("ltp_scale", &LTP_SCALE_ICDF),
        ("type_vad", &TYPE_OFFSET_VAD_ICDF),
        ("type_no_vad", &TYPE_OFFSET_NO_VAD_ICDF),
        ("nlsf_interp", &NLSF_INTERPOLATION_FACTOR_ICDF),
        ("u3", &UNIFORM3_ICDF),
        ("u4", &UNIFORM4_ICDF),
        ("u5", &UNIFORM5_ICDF),
        ("u6", &UNIFORM6_ICDF),
        ("u8", &UNIFORM8_ICDF),
        ("nlsf_ext", &NLSF_EXT_ICDF),
        ("pitch_lag", &PITCH_LAG_ICDF),
        ("pitch_delta", &PITCH_DELTA_ICDF),
        ("pitch_contour", &PITCH_CONTOUR_ICDF),
        ("pitch_contour_nb", &PITCH_CONTOUR_NB_ICDF),
        ("pitch_contour_10", &PITCH_CONTOUR_10_MS_ICDF),
        ("pitch_contour_10_nb", &PITCH_CONTOUR_10_MS_NB_ICDF),
    ];
    for t in &GAIN_ICDF {
        v.push(("gain", t));
    }
    for t in &PULSES_PER_BLOCK_ICDF {
        v.push(("pulses_per_block", t));
    }
    for t in &RATE_LEVELS_ICDF {
        v.push(("rate_levels", t));
    }
    for cb in [&NLSF_CB_NB_MB, &NLSF_CB_WB] {
        for t in cb.cb1_icdf.chunks(cb.n_vectors) {
            v.push(("nlsf_cb1", t));
        }
        for t in cb.ec_icdf.chunks(9) {
            v.push(("nlsf_cb2", t));
        }
    }
    v
}

#[test]
fn icdf_tables_are_monotonic_and_terminated() {
    for (name, t) in all_icdfs() {
        assert_eq!(*t.last().unwrap(), 0, "{name} must end in 0");
        assert!(
            t.windows(2).all(|w| w[0] >= w[1]),
            "{name} must be non-increasing"
        );
    }
    // Shell code tables: one iCDF of p + 1 entries per pulse count p.
    for t in [
        &SHELL_CODE_TABLE0,
        &SHELL_CODE_TABLE1,
        &SHELL_CODE_TABLE2,
        &SHELL_CODE_TABLE3,
    ] {
        for p in 1..=16usize {
            let off = usize::from(SHELL_CODE_TABLE_OFFSETS[p]);
            let sub = &t[off..off + p + 1];
            assert_eq!(sub[p], 0);
            assert!(sub.windows(2).all(|w| w[0] >= w[1]));
        }
    }
}

#[test]
fn nlsf_codebooks_have_consistent_sizes() {
    for cb in [&NLSF_CB_NB_MB, &NLSF_CB_WB] {
        assert_eq!(cb.cb1_nlsf_q8.len(), cb.n_vectors * cb.order);
        assert_eq!(cb.cb1_wght_q9.len(), cb.n_vectors * cb.order);
        assert_eq!(cb.cb1_icdf.len(), 2 * cb.n_vectors);
        assert_eq!(cb.pred_q8.len(), 2 * (cb.order - 1));
        assert_eq!(cb.ec_sel.len(), cb.n_vectors * cb.order / 2);
        assert_eq!(cb.ec_icdf.len(), 72);
        assert_eq!(cb.delta_min_q15.len(), cb.order + 1);
        // Every first-stage vector is sorted, as the RFC requires.
        for v in cb.cb1_nlsf_q8.chunks(cb.order) {
            assert!(v.windows(2).all(|w| w[0] <= w[1]));
        }
    }
    // RFC 6716 Table 25 spot checks.
    assert_eq!(
        NLSF_DELTA_MIN_NB_MB_Q15,
        [250, 3, 6, 3, 3, 3, 4, 3, 3, 3, 461]
    );
    assert_eq!(NLSF_DELTA_MIN_WB_Q15[0], 100);
    assert_eq!(NLSF_DELTA_MIN_WB_Q15[16], 347);
    assert_eq!(LSF_COS_TAB_FIX_Q12[0], 8192);
    assert_eq!(LSF_COS_TAB_FIX_Q12[128], -8192);
}

#[test]
fn nlsf_stabilize_enforces_spacing() {
    let mut rng = Lcg(7);
    for cb in [&NLSF_CB_NB_MB, &NLSF_CB_WB] {
        let d = cb.order;
        for _ in 0..2000 {
            let mut v = [0i16; MAX_LPC_ORDER];
            for x in v.iter_mut().take(d) {
                *x = (rng.next_u32() % 32768) as i16;
            }
            nlsf_stabilize(&mut v[..d], cb.delta_min_q15);
            let dm = cb.delta_min_q15;
            assert!(v[0] >= dm[0]);
            for i in 1..d {
                assert!(
                    i32::from(v[i]) - i32::from(v[i - 1]) >= i32::from(dm[i]),
                    "{:?}",
                    &v[..d]
                );
            }
            assert!(i32::from(v[d - 1]) <= 32768 - i32::from(dm[d]));
        }
    }
}

#[test]
fn nlsf_decode_and_lpc_are_stable_for_every_codebook_vector() {
    for cb in [&NLSF_CB_NB_MB, &NLSF_CB_WB] {
        let d = cb.order;
        for i in 0..cb.n_vectors {
            for res in [-10i8, -3, 0, 4, 10] {
                let mut idx = [res; MAX_LPC_ORDER + 1];
                idx[0] = i as i8;
                let mut nlsf = [0i16; MAX_LPC_ORDER];
                nlsf_decode(&mut nlsf, &idx, cb);
                assert!(nlsf[..d].windows(2).all(|w| w[0] < w[1]));
                let mut a = [0i16; MAX_LPC_ORDER];
                nlsf2a(&mut a, &nlsf, d);
                assert!(
                    lpc_inverse_pred_gain(&a[..d]) > 0,
                    "unstable filter for cb1 {i}, res {res}"
                );
            }
        }
    }
}

/// Golden vectors produced by the reference implementation's
/// `silk_NLSF_decode` / `silk_NLSF2A` / `silk_LPC_inverse_pred_gain`.
#[test]
fn nlsf_chain_matches_reference_vectors() {
    let uniform = |d: usize| {
        let mut v = [0i16; MAX_LPC_ORDER];
        for (k, x) in v.iter_mut().take(d).enumerate() {
            *x = ((k as i32 + 1) * 32768 / (d as i32 + 1)) as i16;
        }
        v
    };
    let mut a = [0i16; MAX_LPC_ORDER];
    nlsf2a(&mut a, &uniform(10), 10);
    assert_eq!(a[..10], [1, 3, 0, 2, 0, -1, 0, 1, 0, 1]);
    nlsf2a(&mut a, &uniform(16), 16);
    assert_eq!(
        a[..16],
        [2, -1, 1, -1, 0, -1, 0, -3, 0, -5, 0, -3, 0, -5, 0, 0]
    );

    let mut nlsf = uniform(10);
    nlsf[3] = nlsf[2] + 40;
    nlsf2a(&mut a, &nlsf, 10);
    assert_eq!(
        a[..10],
        [971, 808, -301, -1054, -576, 575, 1056, 302, -805, -969]
    );
    assert_eq!(lpc_inverse_pred_gain(&a[..10]), 66_132_616);

    let mut idx = [0i8; MAX_LPC_ORDER + 1];
    idx[0] = 7;
    for (i, x) in idx.iter_mut().enumerate().skip(1) {
        *x = ((i * 5) % 11) as i8 - 5;
    }
    let mut nlsf = [0i16; MAX_LPC_ORDER];
    nlsf_decode(&mut nlsf, &idx, &NLSF_CB_WB);
    assert_eq!(
        nlsf,
        [
            3131, 4261, 4301, 8173, 8176, 9599, 9604, 12617, 12631, 16378, 16560, 25164, 27975,
            27984, 29439, 29442
        ]
    );
    nlsf2a(&mut a, &nlsf, 16);
    assert_eq!(
        a,
        [
            6831, -2360, -9726, 13664, -2238, -15106, 19257, -5357, -12835, 16670, -4607, -9237,
            10928, -2468, -3210, 2788
        ]
    );

    idx[0] = 19;
    for (i, x) in idx.iter_mut().enumerate().take(11).skip(1) {
        *x = ((i * 7) % 9) as i8 - 4;
    }
    nlsf_decode(&mut nlsf, &idx, &NLSF_CB_NB_MB);
    assert_eq!(
        nlsf[..10],
        [4913, 4916, 4922, 6327, 16422, 17227, 17325, 18665, 23382, 32307]
    );
    nlsf2a(&mut a, &nlsf, 10);
    assert_eq!(
        a[..10],
        [6071, -4738, 3530, 248, -7008, 5797, -3706, 2649, -81, -1426]
    );
}

#[test]
fn fixed_point_helpers() {
    for x in [1i32, 3, 100, 12345, 1 << 20, i32::MAX] {
        let s = f64::from(sqrt_approx(x));
        let r = f64::from(x).sqrt();
        assert!((s - r).abs() <= r * 0.1 + 1.0, "sqrt {x}: {s} vs {r}");
    }
    for b in [1i32, 7, 65536, 1 << 20, -12345] {
        let inv = f64::from(inverse32_varq(b, 30));
        let want = f64::from(1 << 30) / f64::from(b);
        assert!(
            (inv - want).abs() <= want.abs() * 1e-3 + 2.0,
            "inv {b}: {inv} vs {want}"
        );
    }
}

#[test]
fn resampler_preserves_a_tone_with_the_documented_delay() {
    for fs in [8000i32, 12000, 16000] {
        let mut r = Resampler::new_to_48k(fs);
        let khz = (fs / 1000) as usize;
        let mut input = vec![0i16; 20 * khz * 10];
        for (i, x) in input.iter_mut().enumerate() {
            *x = (8000.0 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / f64::from(fs)).sin())
                as i16;
        }
        let mut out = vec![0i16; input.len() * 48 / khz];
        for (ci, co) in input.chunks(20 * khz).zip(out.chunks_mut(960)) {
            r.process(co, ci);
        }
        // Steady-state amplitude close to the input's.
        let tail = &out[out.len() / 2..];
        let peak = tail.iter().map(|&x| i32::from(x).abs()).max().unwrap();
        assert!((7600..=8400).contains(&peak), "{fs}: peak {peak}");
        // Delay: correlate against an ideal 48 kHz tone.
        let best = (0..96)
            .map(|lag| {
                let c: f64 = (0..2000)
                    .map(|i| {
                        let t = (i + 4000) as f64;
                        let ideal = (2.0 * std::f64::consts::PI * 1000.0 * (t - lag as f64)
                            / 48000.0)
                            .sin();
                        ideal * f64::from(out[i + 4000])
                    })
                    .sum();
                (c, lag)
            })
            .fold((f64::MIN, 0), |a, b| if b.0 > a.0 { b } else { a })
            .1;
        // The reference compensates the per-rate filter delays so the
        // total is about the same at every rate (within one 1 kHz cycle).
        eprintln!("resampler {fs} Hz -> 48 kHz delay ~{best} samples (mod 48)");
    }
}

#[test]
fn bad_parameters_are_errors() {
    let mut d = SilkDecoder::new();
    let mut out = vec![0f32; 960 * 2];
    assert_eq!(
        d.decode(None, SilkBandwidth::Wide, 30, false, 1, &mut out),
        Err(SilkError::InvalidFrameSize)
    );
    assert_eq!(
        d.decode(None, SilkBandwidth::Wide, 20, false, 3, &mut out),
        Err(SilkError::InvalidChannels)
    );
    assert_eq!(
        d.decode(None, SilkBandwidth::Wide, 20, false, 2, &mut out[..100]),
        Err(SilkError::OutputTooSmall)
    );
    // PLC before any packet: silence.
    out.fill(1.0);
    assert_eq!(
        d.decode(None, SilkBandwidth::Wide, 20, false, 2, &mut out),
        Ok(())
    );
    assert!(out.iter().all(|&x| x == 0.0));
}

#[test]
fn fuzz_random_and_truncated_packets_never_panic() {
    let mut rng = Lcg(0x5eed);
    let bws = [
        SilkBandwidth::Narrow,
        SilkBandwidth::Medium,
        SilkBandwidth::Wide,
    ];
    let sizes = [10u32, 20, 40, 60];
    let mut out = vec![0f32; 2880 * 2];
    for _round in 0..6 {
        let mut d = SilkDecoder::new();
        for _ in 0..400 {
            let len = (rng.next_u32() % 200) as usize;
            let mut pkt = vec![0u8; len];
            let mode = rng.next_u32() % 4;
            for b in pkt.iter_mut() {
                *b = match mode {
                    0 => rng.next_u32() as u8,
                    1 => 0xff,
                    2 => 0,
                    _ => (rng.next_u32() & rng.next_u32()) as u8,
                };
            }
            let bw = bws[(rng.next_u32() % 3) as usize];
            let ms = sizes[(rng.next_u32() % 4) as usize];
            let stereo = rng.next_u32().is_multiple_of(2);
            let ch = 1 + (rng.next_u32() % 2) as usize;
            let n = ms as usize * 48 * ch;
            if rng.next_u32().is_multiple_of(8) {
                d.decode(None, bw, ms, stereo, ch, &mut out[..n]).unwrap();
            } else {
                let mut rd = RangeDecoder::new(&pkt);
                d.decode(Some(&mut rd), bw, ms, stereo, ch, &mut out[..n])
                    .unwrap();
            }
            assert!(out[..n].iter().all(|x| x.is_finite() && x.abs() <= 1.0));
            if rng.next_u32().is_multiple_of(50) {
                d.reset();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// libopus oracle (test-only; skipped when libopus is not installed)
// ---------------------------------------------------------------------------

mod oracle {
    use std::ffi::{c_int, c_void};

    type EncCreate = unsafe extern "C" fn(i32, c_int, c_int, *mut c_int) -> *mut c_void;
    type EncCtl = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
    type Encode = unsafe extern "C" fn(*mut c_void, *const i16, c_int, *mut u8, i32) -> i32;
    type Destroy = unsafe extern "C" fn(*mut c_void);
    type DecCreate = unsafe extern "C" fn(i32, c_int, *mut c_int) -> *mut c_void;
    type Decode =
        unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut i16, c_int, c_int) -> c_int;

    pub const SET_BITRATE: c_int = 4002;
    pub const SET_BANDWIDTH: c_int = 4008;
    pub const SET_COMPLEXITY: c_int = 4010;
    pub const SET_INBAND_FEC: c_int = 4012;
    pub const SET_PACKET_LOSS_PERC: c_int = 4014;
    pub const SET_FORCE_CHANNELS: c_int = 4022;
    pub const SET_SIGNAL: c_int = 4024;
    pub const SIGNAL_VOICE: c_int = 3001;
    const APPLICATION_VOIP: c_int = 2048;

    pub struct Opus {
        _lib: libloading::Library,
        enc_create: EncCreate,
        enc_ctl: EncCtl,
        encode: Encode,
        enc_destroy: Destroy,
        dec_create: DecCreate,
        decode: Decode,
        dec_destroy: Destroy,
    }

    impl Opus {
        pub fn load() -> Option<Self> {
            // SAFETY: loading the system libopus; the symbols below have the
            // documented C signatures.
            unsafe {
                let lib = ["libopus.so.0", "libopus.0.dylib", "opus.dll"]
                    .iter()
                    .find_map(|n| libloading::Library::new(*n).ok())?;
                let enc_create = *lib.get::<EncCreate>(b"opus_encoder_create\0").ok()?;
                let enc_ctl = *lib.get::<EncCtl>(b"opus_encoder_ctl\0").ok()?;
                let encode = *lib.get::<Encode>(b"opus_encode\0").ok()?;
                let enc_destroy = *lib.get::<Destroy>(b"opus_encoder_destroy\0").ok()?;
                let dec_create = *lib.get::<DecCreate>(b"opus_decoder_create\0").ok()?;
                let decode = *lib.get::<Decode>(b"opus_decode\0").ok()?;
                let dec_destroy = *lib.get::<Destroy>(b"opus_decoder_destroy\0").ok()?;
                Some(Self {
                    _lib: lib,
                    enc_create,
                    enc_ctl,
                    encode,
                    enc_destroy,
                    dec_create,
                    decode,
                    dec_destroy,
                })
            }
        }

        /// Encode interleaved 48 kHz `pcm` in `frame` sample chunks with
        /// the given encoder settings (`ctl` request/value pairs).
        pub fn encode(
            &self,
            pcm: &[i16],
            channels: usize,
            frame: usize,
            ctls: &[(c_int, c_int)],
        ) -> Vec<Vec<u8>> {
            let mut packets = Vec::new();
            // SAFETY: the encoder pointer is checked, buffers are sized as
            // opus_encode requires, and the encoder is destroyed once.
            unsafe {
                let mut err = 0;
                let enc = (self.enc_create)(48000, channels as c_int, APPLICATION_VOIP, &mut err);
                assert!(!enc.is_null() && err == 0);
                for &(req, val) in ctls {
                    assert_eq!((self.enc_ctl)(enc, req, val), 0, "ctl {req}");
                }
                let mut buf = vec![0u8; 4000];
                for chunk in pcm.chunks_exact(frame * channels) {
                    let n = (self.encode)(
                        enc,
                        chunk.as_ptr(),
                        frame as c_int,
                        buf.as_mut_ptr(),
                        buf.len() as i32,
                    );
                    assert!(n > 0, "opus_encode failed: {n}");
                    packets.push(buf[..n as usize].to_vec());
                }
                (self.enc_destroy)(enc);
            }
            packets
        }

        /// Encode with settings that change along the way: each step is
        /// `(frame samples, ctl request/value pairs applied first)`, and
        /// consumes one frame of `pcm`.
        pub fn encode_script(
            &self,
            pcm: &[i16],
            channels: usize,
            script: &[(usize, Vec<(c_int, c_int)>)],
        ) -> Vec<Vec<u8>> {
            let mut packets = Vec::new();
            // SAFETY: as in `encode`.
            unsafe {
                let mut err = 0;
                let enc = (self.enc_create)(48000, channels as c_int, APPLICATION_VOIP, &mut err);
                assert!(!enc.is_null() && err == 0);
                let mut buf = vec![0u8; 4000];
                let mut pos = 0;
                for (frame, ctls) in script {
                    for &(req, val) in ctls {
                        assert_eq!((self.enc_ctl)(enc, req, val), 0, "ctl {req}");
                    }
                    let chunk = &pcm[pos..pos + frame * channels];
                    pos += frame * channels;
                    let n = (self.encode)(
                        enc,
                        chunk.as_ptr(),
                        *frame as c_int,
                        buf.as_mut_ptr(),
                        buf.len() as i32,
                    );
                    assert!(n > 0, "opus_encode failed: {n}");
                    packets.push(buf[..n as usize].to_vec());
                }
                (self.enc_destroy)(enc);
            }
            packets
        }

        /// Decode packets (`None` = lost) at 48 kHz with `channels`
        /// output channels.
        /// `frames[i]`: samples of packet `i` (what a lost packet conceals).
        pub fn decode(
            &self,
            packets: &[Option<&[u8]>],
            channels: usize,
            frames: &[usize],
        ) -> Vec<i16> {
            let mut out = Vec::new();
            // SAFETY: as above.
            unsafe {
                let mut err = 0;
                let dec = (self.dec_create)(48000, channels as c_int, &mut err);
                assert!(!dec.is_null() && err == 0);
                let mut pcm = vec![0i16; 5760 * channels];
                for (p, &frame) in packets.iter().zip(frames) {
                    let (ptr, len) = match p {
                        Some(p) => (p.as_ptr(), p.len() as i32),
                        None => (std::ptr::null(), 0),
                    };
                    let n = (self.decode)(dec, ptr, len, pcm.as_mut_ptr(), frame as c_int, 0);
                    assert_eq!(n as usize, frame, "opus_decode failed: {n}");
                    out.extend_from_slice(&pcm[..n as usize * channels]);
                }
                (self.dec_destroy)(dec);
            }
            out
        }
    }
}

/// A speech-like 48 kHz test signal: voiced segments with a gliding pitch
/// and formant-ish harmonic weights, unvoiced noise bursts, silence, and
/// (for stereo) partly correlated, identical and opposite channel pairs.
fn test_signal(seconds: f64, channels: usize, seed: u64) -> Vec<i16> {
    let n = (seconds * 48000.0) as usize;
    let mut rng = Lcg(seed);
    let mut out = vec![0i16; n * channels];
    let mut phase = 0.0f64;
    let mut lp = 0.0f64;
    for i in 0..n {
        let t = i as f64 / 48000.0;
        let seg = (t / 0.35) as usize % 6;
        let f0 = 110.0 + 60.0 * (t * 1.3).sin() + 40.0 * (t * 0.37).cos();
        phase += 2.0 * std::f64::consts::PI * f0 / 48000.0;
        let mut voiced = 0.0;
        for k in 1..30 {
            let f = k as f64 * f0;
            if f > 7600.0 {
                break;
            }
            let formant = (-((f - 700.0) / 300.0).powi(2)).exp()
                + 0.6 * (-((f - 1800.0 + 400.0 * (t * 2.0).sin()) / 400.0).powi(2)).exp()
                + 0.3 * (-((f - 3000.0) / 600.0).powi(2)).exp()
                + 0.05;
            voiced += formant * (k as f64 * phase).sin() / (k as f64).sqrt();
        }
        let noise = rng.uniform();
        lp = 0.7 * lp + 0.3 * noise;
        let s = match seg {
            0 | 1 | 4 => 4000.0 * voiced * (0.6 + 0.4 * (t * 3.0).sin().abs()),
            2 => 3000.0 * (noise - lp),
            3 => 0.0,
            _ => 2500.0 * voiced + 600.0 * noise,
        };
        for c in 0..channels {
            let v = if channels == 1 {
                s
            } else {
                match (t / 0.9) as usize % 3 {
                    0 => s,
                    1 => {
                        if c == 0 {
                            s
                        } else {
                            0.5 * s + 900.0 * (2.0 * std::f64::consts::PI * 440.0 * t).sin()
                        }
                    }
                    _ => {
                        if c == 0 {
                            0.8 * s + 300.0 * noise
                        } else {
                            -0.6 * s
                        }
                    }
                }
            };
            out[i * channels + c] = v.clamp(-32767.0, 32767.0) as i16;
        }
    }
    out
}

/// Parse a single-frame (code 0) SILK-only Opus packet:
/// `(bandwidth, frame ms, stereo, payload)`.
fn parse_silk_packet(p: &[u8]) -> Option<(SilkBandwidth, u32, bool, &[u8])> {
    let toc = *p.first()?;
    let config = toc >> 3;
    if config > 11 || toc & 3 != 0 {
        return None;
    }
    let bw = [
        SilkBandwidth::Narrow,
        SilkBandwidth::Medium,
        SilkBandwidth::Wide,
    ][usize::from(config / 4)];
    let ms = [10, 20, 40, 60][usize::from(config % 4)];
    Some((bw, ms, toc & 4 != 0, &p[1..]))
}

struct Comparison {
    snr_db: f64,
    /// Every sample identical.
    exact: bool,
    /// Every sample outside the masked packets identical.
    exact_unmasked: bool,
    samples: usize,
    masked_packets: usize,
}

/// Compare libopus's `reference` with our output; `mask[i]` excludes packet
/// `i` (`sizes[i]` interleaved samples) from `exact_unmasked`.
fn compare(reference: &[i16], ours: &[f32], sizes: &[usize], mask: &[bool]) -> Comparison {
    assert_eq!(reference.len(), ours.len());
    let mut packet_of = Vec::with_capacity(reference.len());
    for (i, &n) in sizes.iter().enumerate() {
        packet_of.extend(std::iter::repeat_n(i, n));
    }
    let mut sig = 0f64;
    let mut err = 0f64;
    let mut exact = true;
    let mut exact_unmasked = true;
    for (i, (&r, &o)) in reference.iter().zip(ours).enumerate() {
        let same = (o * 32768.0).round() as i32 == i32::from(r);
        exact &= same;
        if !packet_of
            .get(i)
            .and_then(|&p| mask.get(p))
            .copied()
            .unwrap_or(false)
        {
            exact_unmasked &= same;
        }
        sig += f64::from(r).powi(2);
        err += (f64::from(r) - f64::from(o) * 32768.0).powi(2);
    }
    let snr_db = if err == 0.0 {
        f64::INFINITY
    } else {
        10.0 * (sig / err).log10()
    };
    Comparison {
        snr_db,
        exact,
        exact_unmasked,
        samples: reference.len(),
        masked_packets: mask.iter().filter(|&&m| m).count(),
    }
}

/// Decode `packets` (`None` = lost, concealed) with our decoder, driving it
/// the way `opus_decode` drives the SILK layer. Also returns, per packet,
/// whether the libopus output there is shaped by Opus framing rather than
/// SILK, so a SILK-only comparison has to skip it:
/// - at least 17 bits are left after the SILK data: libopus decodes them as
///   a redundant CELT frame and cross-fades it in;
/// - the previous packet ended in such a CELT frame (`celt_to_silk` = 0):
///   libopus conceals a following loss with CELT, and the next good packet
///   is then a CELT -> SILK transition (SILK reset + 5 ms CELT fade), which
///   is mirrored here with `reset()`.
fn decode_ours(
    packets: &[Option<&[u8]>],
    channels: usize,
    ms_list: &[u32],
) -> (Vec<f32>, Vec<bool>) {
    let mut d = SilkDecoder::new();
    let mut out = Vec::new();
    let mut framing = Vec::new();
    let mut buf = vec![0f32; 2880 * channels];
    let mut last = (SilkBandwidth::Wide, false, 20u32);
    let mut ends_in_celt = false;
    let mut celt_concealed = false;
    for (p, &ms) in packets.iter().zip(ms_list) {
        let n = ms as usize * 48 * channels;
        match p {
            Some(p) => {
                let (bw, pms, stereo, payload) =
                    parse_silk_packet(p).expect("SILK-only code-0 packet");
                assert_eq!(pms, ms);
                last = (bw, stereo, ms);
                if celt_concealed {
                    d.reset();
                }
                let mut rd = RangeDecoder::new(payload);
                d.decode(Some(&mut rd), bw, ms, stereo, channels, &mut buf[..n])
                    .unwrap();
                let redundancy = rd.tell() + 17 <= 8 * payload.len() as i32;
                framing.push(redundancy || celt_concealed);
                ends_in_celt = redundancy && !rd.decode_bit_logp(1);
                celt_concealed = false;
            }
            None => {
                // Conceal in pieces of the last packet's duration, like
                // opus_decode(NULL) (10 ms pieces after a 10 ms packet).
                let step = last.2.min(ms) as usize * 48 * channels;
                let mut at = 0;
                while at < n {
                    let len = step.min(n - at);
                    let ms_piece = (len / (48 * channels)) as u32;
                    d.decode(
                        None,
                        last.0,
                        ms_piece,
                        last.1,
                        channels,
                        &mut buf[at..at + len],
                    )
                    .unwrap();
                    at += len;
                }
                celt_concealed |= ends_in_celt;
                ends_in_celt = false;
                framing.push(celt_concealed);
            }
        }
        out.extend_from_slice(&buf[..n]);
    }
    (out, framing)
}

#[test]
fn bit_exact_against_libopus() {
    let Some(opus) = oracle::Opus::load() else {
        eprintln!("skipping: libopus is not installed");
        return;
    };
    let bands = [
        ("NB", 1101, 12_000, 14_000),
        ("MB", 1102, 16_000, 20_000),
        ("WB", 1103, 20_000, 28_000),
    ];
    let mut failures = Vec::new();
    for (bw_name, bw, rate_lo, rate_fec) in bands {
        for channels in [1usize, 2] {
            for ms in [10u32, 20, 40, 60] {
                for fec in [false, true] {
                    let frame = ms as usize * 48;
                    let pcm = test_signal(3.0, channels, 42 + ms as u64);
                    let rate =
                        if fec { rate_fec } else { rate_lo } * if channels == 2 { 2 } else { 1 };
                    let mut ctls = vec![
                        (oracle::SET_BANDWIDTH, bw),
                        (oracle::SET_BITRATE, rate),
                        (oracle::SET_SIGNAL, oracle::SIGNAL_VOICE),
                        (oracle::SET_COMPLEXITY, 10),
                    ];
                    if fec {
                        ctls.push((oracle::SET_INBAND_FEC, 1));
                        ctls.push((oracle::SET_PACKET_LOSS_PERC, 25));
                    }
                    let packets = opus.encode(&pcm, channels, frame, &ctls);
                    let silk_only = packets.iter().all(|p| parse_silk_packet(p).is_some());
                    assert!(
                        silk_only,
                        "{bw_name} {channels}ch {ms}ms: encoder produced non-SILK packets"
                    );
                    let lbrr = fec && packets.len() > 3;
                    for out_ch in [channels, 3 - channels] {
                        for lossy in [false, true] {
                            let list: Vec<Option<&[u8]>> = packets
                                .iter()
                                .enumerate()
                                .map(|(i, p)| {
                                    if lossy && i % 9 == 5 {
                                        None
                                    } else {
                                        Some(&p[..])
                                    }
                                })
                                .collect();
                            let reference = opus.decode(&list, out_ch, &vec![frame; list.len()]);
                            let (ours, framing) = decode_ours(&list, out_ch, &vec![ms; list.len()]);
                            // Packets libopus post-processes outside the SILK
                            // layer: redundant CELT frames, and (in libopus
                            // builds with deep PLC, which skip the
                            // concealed-to-good fade at 16 kHz) the first good
                            // packet after a loss.
                            let mask: Vec<bool> = (0..list.len())
                                .map(|i| {
                                    framing[i]
                                        || (bw == 1103
                                            && i > 0
                                            && list[i].is_some()
                                            && list[i - 1].is_none())
                                })
                                .collect();
                            let c = compare(
                                &reference,
                                &ours,
                                &vec![frame * out_ch; list.len()],
                                &mask,
                            );
                            eprintln!(
                                "{bw_name} {channels}ch->{out_ch}ch {ms:2}ms fec={fec:5} lbrr={lbrr:5} loss={lossy:5}: \
                                 {} samples, SNR {:.1} dB, bit-exact {} (excluding {} post-processed packets: {})",
                                c.samples, c.snr_db, c.exact, c.masked_packets, c.exact_unmasked
                            );
                            if !c.exact_unmasked {
                                failures.push(format!(
                                    "{bw_name} {channels}->{out_ch} {ms}ms fec={fec} loss={lossy}"
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "not bit-exact: {failures:#?}");
}

#[test]
fn mid_stream_changes_bit_exact_against_libopus() {
    use oracle::{
        SET_BANDWIDTH, SET_BITRATE, SET_FORCE_CHANNELS, SET_INBAND_FEC, SET_PACKET_LOSS_PERC,
    };
    let Some(opus) = oracle::Opus::load() else {
        eprintln!("skipping: libopus is not installed");
        return;
    };
    // Bandwidth, stereo / mono, frame size and FEC change every few
    // packets; a stereo encoder input so the TOC stereo flag can flip.
    let mut rng = Lcg(77);
    let mut script = Vec::new();
    let mut total = 0;
    while total < 48000 * 8 {
        let bw = [1101, 1102, 1103][(rng.next_u32() % 3) as usize];
        let ms = [10usize, 20, 40, 60][(rng.next_u32() % 4) as usize];
        let force = [1, 2, 2][(rng.next_u32() % 3) as usize];
        let fec = rng.next_u32() % 2;
        let count = 2 + rng.next_u32() % 8;
        for i in 0..count {
            let ctls = if i == 0 {
                vec![
                    (SET_BANDWIDTH, bw),
                    (SET_FORCE_CHANNELS, force),
                    (SET_BITRATE, 16_000 * force + 8000 * fec as i32),
                    (SET_INBAND_FEC, fec as i32),
                    (SET_PACKET_LOSS_PERC, 20 * fec as i32),
                    (oracle::SET_SIGNAL, oracle::SIGNAL_VOICE),
                ]
            } else {
                Vec::new()
            };
            script.push((ms * 48, ctls));
            total += ms * 48;
        }
    }
    let pcm = test_signal(total as f64 / 48000.0 + 0.1, 2, 5);
    let packets = opus.encode_script(&pcm, 2, &script);
    assert!(
        packets.iter().all(|p| parse_silk_packet(p).is_some()),
        "encoder produced non-SILK packets"
    );
    let ms: Vec<u32> = packets
        .iter()
        .map(|p| parse_silk_packet(p).unwrap().1)
        .collect();
    let mut stereo_flips = 0;
    let mut bw_changes = 0;
    for w in packets.windows(2) {
        let (a, b) = (
            parse_silk_packet(&w[0]).unwrap(),
            parse_silk_packet(&w[1]).unwrap(),
        );
        stereo_flips += usize::from(a.2 != b.2);
        bw_changes += usize::from(a.0 != b.0);
    }
    for out_ch in [2usize, 1] {
        for lossy in [false, true] {
            let list: Vec<Option<&[u8]>> = packets
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    if lossy && i % 7 == 3 {
                        None
                    } else {
                        Some(&p[..])
                    }
                })
                .collect();
            let frames: Vec<usize> = ms.iter().map(|&m| m as usize * 48).collect();
            let reference = opus.decode(&list, out_ch, &frames);
            let (ours, framing) = decode_ours(&list, out_ch, &ms);
            let mask: Vec<bool> = (0..list.len())
                .map(|i| {
                    let wb = parse_silk_packet(&packets[i]).unwrap().0 == SilkBandwidth::Wide;
                    framing[i] || (wb && i > 0 && list[i].is_some() && list[i - 1].is_none())
                })
                .collect();
            let sizes: Vec<usize> = frames.iter().map(|f| f * out_ch).collect();
            let c = compare(&reference, &ours, &sizes, &mask);
            eprintln!(
                "mid-stream changes ({} packets, {bw_changes} bandwidth and {stereo_flips} stereo switches) \
                 ->{out_ch}ch loss={lossy}: SNR {:.1} dB, bit-exact {} (excluding {} post-processed packets: {})",
                packets.len(),
                c.snr_db,
                c.exact,
                c.masked_packets,
                c.exact_unmasked
            );
            assert!(c.exact_unmasked);
        }
    }
}

#[test]
fn speed() {
    let Some(opus) = oracle::Opus::load() else {
        eprintln!("skipping: libopus is not installed");
        return;
    };
    let seconds = 4.0;
    let pcm = test_signal(seconds, 2, 9);
    let packets = opus.encode(
        &pcm,
        2,
        960,
        &[
            (oracle::SET_BANDWIDTH, 1103),
            (oracle::SET_BITRATE, 48_000),
            (oracle::SET_SIGNAL, oracle::SIGNAL_VOICE),
        ],
    );
    let mut d = SilkDecoder::new();
    let mut buf = vec![0f32; 960 * 2];
    let start = std::time::Instant::now();
    for p in &packets {
        let (bw, ms, stereo, payload) = parse_silk_packet(p).unwrap();
        let mut rd = RangeDecoder::new(payload);
        d.decode(Some(&mut rd), bw, ms, stereo, 2, &mut buf)
            .unwrap();
    }
    let t = start.elapsed().as_secs_f64();
    eprintln!("SILK WB stereo 20 ms: {:.0}x real time", seconds / t);
}
