//! RPU parser and reshaping tests. `P5_LIBDOVI` / `P81_LIBDOVI` are RPUs
//! written by libdovi (dovi_tool's library, `dovi_generate_from_json`);
//! the hand-built ones come from [`RpuWriter`] below and were checked to
//! parse the same in libdovi (`dovi_parse_unspec62_nalu`).

use super::*;
use crate::TrackKind;

/// libdovi, profile 5, CM v4.0: identity curves, L1 (0, 2828, 1229), one
/// L2 (target 2081, neutral trims), L6 (1000 / 1 / 1000 / 400), and the
/// CM v4.0 blocks; 11 emulation prevention bytes.
const P5_LIBDOVI: &str = concat!(
    "7c01190809004061b6506f003ff801ffc00fffd0000008000006800000400000",
    "340000030200000301a2000031f06912000fc5b04432000010bea57000000300",
    "008000000300800000042b9fea3fea3fea342b9fea3fea3fea342b9ffff00000",
    "0300000300000300064200f80e151430080058626680c0282180080080080080",
    "04000100a0000003000003000003024180fa000040fa00640a301c0040040002",
    "09007fc000450b010000030064f90dcd80",
);

/// libdovi, profile 8.1, CM v2.9: limited-range BL, L1 (7, 3079, 1600),
/// L6 (4000 / 50 / 1500 / 300).
const P81_LIBDOVI: &str = concat!(
    "7c0119080908406136506f003ff801ffc00fffd0000008000006800000400000",
    "340000030200000301a2566000035ea2566f9fceb1c256644ca0000010000003",
    "0080000003008000000301c36224301860a5e308e0514000001a63e5affff000",
    "000300000300000300060207dce01510300803e03b2000805000000300000300",
    "00030120c1f4000640bb8025806394038980",
);

/// A Blu-ray's two-layer RPU (profile 7) whose enhancement layer adds
/// nothing, and the same one in dovi_tool's profile 8.1 (its test files).
const P7_MEL: &str = concat!(
    "7c011908090840613650af003ff801ffc00ffc001fffa000001000000d000003",
    "0080000068000004000003000040000020000020000003000400000302000003",
    "020000030000400000200000200000344acc00006bd44acdf3f9d6384acc8994",
    "000003020000030010000003001000000300386c4486030c14bc611c0a280000",
    "03034c7cb5fffe0000030000030000030000c0401f01c2a2003008004f930f01",
    "0115f0ae448301f40000800000030000f91f77ee80",
);

/// See [`P7_MEL`].
const P7_MEL_AS_81: &str = concat!(
    "7c0119080908406136506f003ff801ffc00fffd0000008000006800000400000",
    "340000030200000301a2566000035ea2566f9fceb1c256644ca0000010000003",
    "0080000003008000000301c36224301860a5e308e0514000001a63e5affff000",
    "000300000300000300060200f80e15103008004f930f010115f0ae448301f400",
    "008000000300008cf420d580",
);

/// A profile 7 RPU with a full enhancement layer (dovi_tool's test file).
const P7_FEL: &str = concat!(
    "7c011908090840613650ae20002008020080200802007f801ffc00ffc001fffa",
    "0000030100000300d0000008000006800000400000340000030200000301a000",
    "001000000d0000030080000068000004000003034000002000000a86d9e67b2f",
    "863efc189e6029e98c06b8c566a7cd5f8dffcb6d8c39e38a9981b86ca6790f40",
    "5f434cb7d80e9e04c349fd3bb77ec2cd5de3a147d44c0a2e8062164a029b5d59",
    "500ed38f58c46c4ec13a14582cff3023536d57bbb6e411483b92966413698fce",
    "6bc31bd620fadd405bbef4643160b1f01bf2eefbf2a5e2f3ccb4abf3cc398377",
    "9e7568311b004800004004004000004012000010010010000010048000040040",
    "040000072566000035ea2566f9fceb1c256644ca000003010000030008000003",
    "0008000003001c36224301860a5e308e051400000301a63e5affff0000030000",
    "03000003000060200f80e1518030080059ca1200c028218df825800800614000",
    "02022a512088050000030002281150120c07d000020d60015eb8f29d8280",
);

/// The libdovi Profile 5 RPU NAL unit (for other modules' tests).
pub(crate) fn p5_rpu_nal() -> Vec<u8> {
    hex(P5_LIBDOVI)
}

/// The libdovi Profile 8.1 RPU NAL unit.
pub(crate) fn p81_rpu_nal() -> Vec<u8> {
    hex(P81_LIBDOVI)
}

/// A Profile 5 RPU NAL unit with gentle, realistic curves (luma in three
/// order-2 pieces, chroma order-2 MMR close to identity), for the
/// renderers' tests.
pub(crate) fn p5_reshaping_nal() -> Vec<u8> {
    let luma = WCurve {
        pivots: vec![0, 400, 800, 1023],
        pieces: (0..3)
            .map(|i| {
                let f = f64::from(i);
                WPiece::Poly(vec![
                    Fx::of(0.004 * f),
                    Fx::of(1.06 - 0.03 * f),
                    Fx::of(-0.07 + 0.01 * f),
                ])
            })
            .collect(),
    };
    let chroma = |own: usize, cross: f64| {
        let mut first = [Fx::of(0.0); 7];
        first[0] = Fx::of(-0.02 * cross);
        first[own] = Fx::of(0.94);
        first[3 - own] = Fx::of(0.015 * cross);
        first[3] = Fx::of(0.02);
        first[4 + own - 1] = Fx::of(-0.01 * cross);
        let mut second = [Fx::of(0.0); 7];
        second[own] = Fx::of(0.035);
        second[6] = Fx::of(0.004 * cross);
        WCurve {
            pivots: vec![0, 1023],
            pieces: vec![WPiece::Mmr(Fx::of(0.025), vec![first, second])],
        }
    };
    RpuWriter {
        curves: [luma, chroma(1, 1.0), chroma(2, -1.0)],
        ext_blocks: Some(vec![level1(0, 2900, 1200)]),
        ..Default::default()
    }
    .nal()
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

/// The Profile 5 IPT matrices of dovi_tool's defaults.
const P5_YCC_TO_RGB: [i16; 9] = [8192, 799, 1681, 8192, -933, 1091, 8192, 267, -5545];
const P5_RGB_TO_LMS: [i16; 9] = [17081, -349, -349, -349, 17081, -349, -349, -349, 17081];

#[test]
fn libdovi_profile5_rpu() {
    let rpu = RpuParser::new().parse(&hex(P5_LIBDOVI)).unwrap();
    let h = &rpu.header;
    assert_eq!((h.rpu_type, h.rpu_format), (2, 18));
    assert_eq!((h.vdr_rpu_profile, h.vdr_rpu_level), (0, 0));
    assert!(h.vdr_seq_info_present && h.bl_video_full_range_flag);
    assert_eq!((h.coefficient_data_type, h.coefficient_log2_denom), (0, 23));
    assert_eq!(
        (h.bl_bit_depth, h.el_bit_depth, h.vdr_bit_depth),
        (10, 10, 12)
    );
    assert!(h.disable_residual_flag && h.vdr_dm_metadata_present && !h.use_prev_vdr_rpu);
    assert_eq!(h.guessed_profile(), 5);

    let m = &rpu.mapping;
    assert_eq!(m.vdr_rpu_id, 0);
    assert_eq!((m.num_x_partitions, m.num_y_partitions), (1, 1));
    assert!(m.nlq.is_none());
    for curve in &m.curves {
        assert_eq!(curve.pivots, [0, 1023]);
        assert_eq!(
            curve.pieces,
            [ReshapePiece::Polynomial {
                order: 1,
                coef: [0.0, 1.0, 0.0]
            }]
        );
    }

    let dm = rpu.dm.as_ref().unwrap();
    assert_eq!(dm.ycc_to_rgb_coef, P5_YCC_TO_RGB);
    assert_eq!(dm.ycc_to_rgb_offset, [0, 1 << 27, 1 << 27]);
    assert_eq!(dm.rgb_to_lms_coef, P5_RGB_TO_LMS);
    assert_eq!(dm.nonlinear_offset(), [0.0, 0.5, 0.5]);
    assert_eq!(dm.signal_eotf, 65535);
    assert_eq!(dm.signal_bit_depth, 12);
    assert_eq!(dm.signal_full_range_flag, 1);
    assert_eq!(
        dm.level1,
        Some(DmLevel1 {
            min_pq: 0,
            max_pq: 2828,
            avg_pq: 1229
        })
    );
    assert_eq!(dm.level2.len(), 1);
    assert_eq!(dm.level2[0].target_max_pq, 2081);
    assert_eq!(dm.level2[0].trim_slope, 2048);
    assert_eq!(dm.level2[0].ms_weight, 2048);
    assert_eq!(
        dm.level6,
        Some(DmLevel6 {
            max_display_mastering_luminance: 1000,
            min_display_mastering_luminance: 1,
            max_content_light_level: 1000,
            max_frame_average_light_level: 400,
        })
    );
    // The CM v2.9 list (libdovi adds an L5), then the CM v4.0 one.
    assert_eq!(dm.ext_block_levels, [1, 2, 5, 6, 3, 9, 254, 11]);

    let reshape = rpu.reshape();
    assert_eq!(reshape.profile, 5);
    let l1 = reshape.l1.unwrap();
    assert!((l1.max_pq - 2828.0 / 4095.0).abs() < 1e-6);
    // PQ 2828 / 4095 is about 570 nits.
    let peak = reshape.peak_nits().unwrap();
    assert!((peak - crate::render::pq_signal_to_nits(2828.0 / 4095.0)).abs() < 0.01);
    assert!((560.0..580.0).contains(&peak), "{peak}");
    assert_eq!(reshape.hdr_metadata().max_cll, Some(1000));
    assert_eq!(reshape.hdr_metadata().max_fall, Some(400));
    // Identity curves.
    for s in [[0.0, 0.5, 0.5], [0.3, 0.2, 0.9], [1.0, 1.0, 0.0]] {
        assert_eq!(reshape.apply(s), s);
    }
}

#[test]
fn libdovi_profile8_rpu() {
    let rpu = RpuParser::new().parse(&hex(P81_LIBDOVI)).unwrap();
    assert_eq!(rpu.header.vdr_rpu_profile, 1);
    assert!(!rpu.header.bl_video_full_range_flag);
    assert_eq!(rpu.header.guessed_profile(), 8);
    let dm = rpu.dm.unwrap();
    assert_eq!(
        dm.level1,
        Some(DmLevel1 {
            min_pq: 7,
            max_pq: 3079,
            avg_pq: 1600
        })
    );
    assert_eq!(dm.level6.unwrap().max_display_mastering_luminance, 4000);
    assert_eq!(dm.level6.unwrap().min_display_mastering_luminance, 50);
    assert_eq!(dm.level6.unwrap().max_content_light_level, 1500);
    // libdovi adds an L5 (active area) block of its own.
    assert_eq!(dm.ext_block_levels, [1, 5, 6]);
    assert_eq!(
        parse_header(&hex(P81_LIBDOVI)).unwrap().guessed_profile(),
        8
    );
}

#[test]
fn every_rpu_form_parses_and_bad_ones_fail() {
    let nal = hex(P5_LIBDOVI);
    let unescaped = rbsp_from_ebsp(&nal[2..]);
    assert_eq!(unescaped[0], RPU_PREFIX);
    let mut parser = RpuParser::new();
    let full = parser.parse(&nal).unwrap();
    // No NAL header (unescaped), with and without the 0x19 prefix, and with
    // trailing zero bytes.
    assert_eq!(parser.parse(&unescaped).unwrap(), full);
    assert_eq!(parser.parse(&unescaped[1..]).unwrap(), full);
    let mut padded = nal.clone();
    padded.extend([0, 0]);
    assert_eq!(parser.parse(&padded).unwrap(), full);

    // A flipped payload bit fails the CRC.
    let mut bad = nal.clone();
    bad[20] ^= 0x10;
    assert!(parser.parse(&bad).is_err());
    // No terminator.
    assert!(parser.parse(&nal[..nal.len() - 1]).is_err());
    assert!(parser.parse(&[]).is_err());
    assert!(parser.parse(&[0x7c, 0x01]).is_err());
    assert!(parse_header(&bad).is_none());
}

#[test]
fn crc_matches_the_mpeg2_check_value() {
    assert_eq!(crc32_mpeg2(u32::MAX, b"123456789"), 0x0376_E6E7);
}

// ---------------------------------------------------------------------------
// Writer
// ---------------------------------------------------------------------------

const DENOM: u32 = 23;

/// A fixed-point coefficient: (integer part, fraction / 2^DENOM).
#[derive(Clone, Copy, Debug)]
struct Fx(i32, u32);

impl Fx {
    fn of(v: f64) -> Self {
        let int = v.floor();
        let frac = ((v - int) * f64::from(1u32 << DENOM)).round() as u32;
        Fx(int as i32, frac)
    }
    fn value(self) -> f64 {
        f64::from(self.0) + f64::from(self.1) / f64::from(1u32 << DENOM)
    }
}

#[derive(Clone, Debug)]
enum WPiece {
    Poly(Vec<Fx>),
    /// Linear interpolation: the start value (first piece only) and the
    /// end value.
    Lin(Option<Fx>, Fx),
    Mmr(Fx, Vec<[Fx; 7]>),
}

#[derive(Clone, Debug)]
struct WCurve {
    /// Cumulative pivots (written as steps).
    pivots: Vec<u16>,
    pieces: Vec<WPiece>,
}

#[derive(Clone, Debug)]
struct RpuWriter {
    vdr_rpu_profile: u8,
    full_range: bool,
    seq_info: bool,
    use_prev: Option<u8>,
    rpu_id: u8,
    curves: [WCurve; 3],
    /// (level, payload bytes) of each CM v2.9 extension block; `None`:
    /// no DM metadata.
    ext_blocks: Option<Vec<(u8, Vec<u8>)>>,
    /// CM v4.0 blocks.
    ext_blocks_v4: Vec<(u8, Vec<u8>)>,
}

fn identity() -> WCurve {
    WCurve {
        pivots: vec![0, 1023],
        pieces: vec![WPiece::Poly(vec![Fx(0, 0), Fx(1, 0)])],
    }
}

impl Default for RpuWriter {
    fn default() -> Self {
        Self {
            vdr_rpu_profile: 0,
            full_range: true,
            seq_info: true,
            use_prev: None,
            rpu_id: 0,
            curves: [identity(), identity(), identity()],
            ext_blocks: Some(Vec::new()),
            ext_blocks_v4: Vec::new(),
        }
    }
}

fn level1(min: u16, max: u16, avg: u16) -> (u8, Vec<u8>) {
    let mut w = BitWriter::default();
    for v in [min, max, avg] {
        w.put(u64::from(v), 12);
    }
    w.align();
    (1, w.bytes)
}

impl RpuWriter {
    fn coef(w: &mut BitWriter, c: Fx, signed: bool) {
        if signed {
            w.se(c.0);
        } else {
            w.ue(c.0 as u32);
        }
        w.put(u64::from(c.1), DENOM);
    }

    /// The UNSPEC62 NAL unit, emulation prevention included.
    fn nal(&self) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.put(2, 6); // rpu_type
        w.put(18, 11); // rpu_format
        w.put(u64::from(self.vdr_rpu_profile), 4);
        w.put(0, 4); // vdr_rpu_level
        w.bit(self.seq_info);
        if self.seq_info {
            w.bit(false); // chroma_resampling_explicit_filter_flag
            w.put(0, 2); // coefficient_data_type
            w.ue(DENOM);
            w.put(1, 2); // vdr_rpu_normalized_idc
            w.bit(self.full_range);
            w.ue(2); // bl_bit_depth_minus8
            w.ue(2); // el_bit_depth_minus8
            w.ue(4); // vdr_bit_depth_minus8
            w.bit(false); // spatial_resampling_filter_flag
            w.put(0, 3);
            w.bit(false); // el_spatial_resampling_filter_flag
            w.bit(true); // disable_residual_flag
        }
        w.bit(self.ext_blocks.is_some());
        w.bit(self.use_prev.is_some());
        if let Some(id) = self.use_prev {
            w.ue(u32::from(id));
        } else {
            w.ue(u32::from(self.rpu_id));
            w.ue(0); // mapping_color_space
            w.ue(0); // mapping_chroma_format_idc
            for curve in &self.curves {
                w.ue(curve.pivots.len() as u32 - 2);
                let mut prev = 0;
                for &p in &curve.pivots {
                    w.put(u64::from(p - prev), 10);
                    prev = p;
                }
            }
            w.ue(0); // num_x_partitions_minus1
            w.ue(0); // num_y_partitions_minus1
            for curve in &self.curves {
                for piece in &curve.pieces {
                    match piece {
                        WPiece::Poly(coef) => {
                            w.ue(0);
                            w.ue(coef.len() as u32 - 2);
                            if coef.len() == 2 {
                                w.bit(false); // linear_interp_flag
                            }
                            for &c in coef {
                                Self::coef(&mut w, c, true);
                            }
                        }
                        WPiece::Lin(start, end) => {
                            w.ue(0);
                            w.ue(0);
                            w.bit(true);
                            if let Some(start) = start {
                                Self::coef(&mut w, *start, false);
                            }
                            Self::coef(&mut w, *end, false);
                        }
                        WPiece::Mmr(constant, orders) => {
                            w.ue(1);
                            w.put(orders.len() as u64 - 1, 2);
                            Self::coef(&mut w, *constant, true);
                            for row in orders {
                                for &c in row {
                                    Self::coef(&mut w, c, true);
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(blocks) = &self.ext_blocks {
            w.ue(0); // affected_dm_metadata_id
            w.ue(0); // current_dm_metadata_id
            w.ue(0); // scene_refresh_flag
            for c in P5_YCC_TO_RGB {
                w.put(u64::from(c as u16), 16);
            }
            for o in [0u32, 1 << 27, 1 << 27] {
                w.put(u64::from(o), 32);
            }
            for c in P5_RGB_TO_LMS {
                w.put(u64::from(c as u16), 16);
            }
            w.put(65535, 16); // signal_eotf
            w.put(0, 16);
            w.put(0, 16);
            w.put(0, 32);
            w.put(12, 5); // signal_bit_depth
            w.put(0, 2);
            w.put(0, 2);
            w.put(1, 2); // signal_full_range_flag
            w.put(62, 12); // source_min_pq
            w.put(3696, 12); // source_max_pq
            w.put(42, 10); // source_diagonal
            for list in [blocks, &self.ext_blocks_v4] {
                if std::ptr::eq(list, &self.ext_blocks_v4) && list.is_empty() {
                    break;
                }
                w.ue(list.len() as u32);
                w.align();
                for (level, payload) in list {
                    w.ue(payload.len() as u32);
                    w.put(u64::from(*level), 8);
                    for &b in payload {
                        w.put(u64::from(b), 8);
                    }
                }
            }
        }
        w.align();
        rpu_nal(&w.bytes)
    }
}

/// The NAL unit around the body of an RPU.
fn rpu_nal(body: &[u8]) -> Vec<u8> {
    let mut rbsp = vec![RPU_PREFIX];
    rbsp.extend(body);
    rbsp.extend(crc32_mpeg2(u32::MAX, body).to_be_bytes());
    rbsp.push(0x80);
    let mut nal = vec![0x7c, 0x01];
    crate::bitstream::ebsp_from_rbsp(&rbsp, &mut nal);
    nal
}

/// Some encoders put a whole byte of padding where the metadata ends on a
/// whole byte already, and some pad the unit behind its end with anything.
#[test]
fn padding_before_the_checksum_and_behind_the_end_is_none_of_the_rpu() {
    let blocks = [
        vec![
            level1(0, 2941, 1088),
            (2, vec![0x80; 11]),
            (4, vec![0; 3]),
            (6, vec![0; 8]),
        ],
        vec![level1(0, 2941, 1088), (5, vec![0; 7]), (6, vec![0; 8])],
        vec![level1(0, 2941, 1088)],
    ];
    for (i, blocks) in blocks.into_iter().enumerate() {
        let rpu = RpuWriter {
            ext_blocks: Some(blocks),
            ..Default::default()
        };
        let plain = RpuParser::new().parse(&rpu.nal()).unwrap();
        let body = rpu_payload(&rpu.nal()).unwrap();
        for zeros in 1..=2 {
            let padded = rpu_nal(&[&body[..], &[0, 0][..zeros]].concat());
            let read = RpuParser::new().parse(&padded).unwrap();
            assert_eq!(read, plain, "set {i} and {zeros} bytes");
            assert_eq!(read.dm.unwrap().level1.unwrap().max_pq, 2941);
        }
        for behind in [&[0x80, 0x12, 0, 7][..], &[1], &[0, 0x80], &[0x80, 0x80]] {
            let padded = [&rpu.nal()[..], behind].concat();
            assert_eq!(
                RpuParser::new().parse(&padded).unwrap(),
                plain,
                "{behind:?}"
            );
        }
    }
    // The same in a two-layer one on its way to a television.
    let mel = hex(P7_MEL);
    let body = rpu_payload(&mel).unwrap();
    let single = |nal: &[u8]| {
        let single = RpuParser::new().to_profile81(nal).unwrap();
        RpuParser::new().parse(&single).unwrap()
    };
    let padded = rpu_nal(&[&body[..], &[0]].concat());
    assert_eq!(single(&padded).dm, single(&mel).dm);
}

/// A typical Profile 5 RPU: luma in 8 order-2 polynomial pieces, each
/// chroma component one order-3 MMR piece over [0, 1023].
fn profile5_typical() -> RpuWriter {
    let luma_pivots = vec![0, 101, 212, 337, 469, 608, 752, 895, 1023];
    let luma_pieces = (0..8)
        .map(|i| {
            let f = f64::from(i);
            WPiece::Poly(vec![
                Fx::of(-0.0123 + 0.004 * f),
                Fx::of(1.071 - 0.05 * f),
                Fx::of(-0.0517 + 0.031 * f),
            ])
        })
        .collect();
    let mmr = |sign: f64| {
        WPiece::Mmr(
            Fx::of(0.5 - 0.01 * sign),
            vec![
                [
                    Fx::of(-0.031 * sign),
                    Fx::of(0.83),
                    Fx::of(0.042 * sign),
                    Fx::of(0.071),
                    Fx::of(-0.052),
                    Fx::of(0.013 * sign),
                    Fx::of(-0.04),
                ],
                [
                    Fx::of(0.011),
                    Fx::of(0.123 * sign),
                    Fx::of(-0.071),
                    Fx::of(0.0021),
                    Fx::of(0.0315 * sign),
                    Fx::of(-0.0093),
                    Fx::of(0.0177),
                ],
                [
                    Fx::of(-0.0012),
                    Fx::of(-0.0451),
                    Fx::of(0.0031 * sign),
                    Fx::of(-0.0004),
                    Fx::of(0.0008),
                    Fx::of(0.0016 * sign),
                    Fx::of(-0.0011),
                ],
            ],
        )
    };
    RpuWriter {
        curves: [
            WCurve {
                pivots: luma_pivots,
                pieces: luma_pieces,
            },
            WCurve {
                pivots: vec![0, 1023],
                pieces: vec![mmr(1.0)],
            },
            WCurve {
                pivots: vec![0, 1023],
                pieces: vec![mmr(-1.0)],
            },
        ],
        ext_blocks: Some(vec![level1(62, 3079, 1430)]),
        ..Default::default()
    }
}

/// Reference reshaping straight from the writer's numbers (f64, term by
/// term as libplacebo's `pl_shader_dovi_reshape` writes it).
fn reference(rpu: &RpuWriter, sig: [f64; 3]) -> [f64; 3] {
    let sig = sig.map(|v| v.clamp(0.0, 1.0));
    let mut out = [0.0; 3];
    for (c, curve) in rpu.curves.iter().enumerate() {
        // Pivots rounded as the f32 ones are, so a sample right on a pivot
        // picks the same piece.
        let piv: Vec<f64> = curve
            .pivots
            .iter()
            .map(|&p| f64::from((f64::from(p) / 1023.0) as f32))
            .collect();
        let s = sig[c];
        let mut i = 0;
        while i + 1 < curve.pieces.len() && s >= piv[i + 1] {
            i += 1;
        }
        let v = match &curve.pieces[i] {
            WPiece::Poly(k) => {
                let k: Vec<f64> = k.iter().map(|c| c.value()).collect();
                k[0] + k[1] * s + k.get(2).copied().unwrap_or(0.0) * s * s
            }
            WPiece::Lin(start, end) => {
                let start = start
                    .map(Fx::value)
                    .unwrap_or_else(|| match &curve.pieces[i - 1] {
                        WPiece::Lin(_, e) => e.value(),
                        _ => unreachable!(),
                    });
                let t = (s - piv[i]) / (piv[i + 1] - piv[i]);
                start + (end.value() - start) * t
            }
            WPiece::Mmr(constant, orders) => {
                let [a, b, d] = sig;
                let terms = [a, b, d, a * b, a * d, b * d, a * b * d];
                let mut v = constant.value();
                for (k, row) in orders.iter().enumerate() {
                    for (coef, term) in row.iter().zip(terms) {
                        v += coef.value() * term.powi(k as i32 + 1);
                    }
                }
                v
            }
        };
        out[c] = v.clamp(piv[0], *piv.last().unwrap());
    }
    out
}

/// The shaders' evaluation, from [`DoviReshape::gpu_data`] alone (the
/// GLSL / WGSL / HLSL `dovi_reshape` written in Rust).
fn eval_packed(gpu: &[[f32; 4]], sig: [f32; 3]) -> [f32; 3] {
    let sig = sig.map(|v| v.clamp(0.0, 1.0));
    let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
    let sx = [
        sig[0] * sig[1],
        sig[0] * sig[2],
        sig[1] * sig[2],
        sig[0] * sig[1] * sig[2],
    ];
    std::array::from_fn(|c| {
        let base = 1 + c * DOVI_COMP_VEC4S;
        let s = sig[c];
        let piv: Vec<f32> = gpu[base + 1]
            .iter()
            .chain(&gpu[base + 2])
            .copied()
            .collect();
        let i = piv.iter().filter(|&&p| s >= p).count();
        let k = gpu[base + 3 + i];
        let v = if k[3] == 0.0 {
            (k[2] * s + k[1]) * s + k[0]
        } else {
            let m = base + 3 + MAX_PIECES + 6 * i;
            let mut v = k[0];
            let (mut p, mut q) = (sig, sx);
            for order in 0..k[3] as usize {
                v += dot(&gpu[m + 2 * order][..3], &p) + dot(&gpu[m + 2 * order + 1], &q);
                for j in 0..3 {
                    p[j] *= sig[j];
                }
                for j in 0..4 {
                    q[j] *= sx[j];
                }
            }
            v
        };
        v.clamp(gpu[base][0], gpu[base][1])
    })
}

fn sample_grid() -> Vec<[f32; 3]> {
    let mut out = Vec::new();
    for i in 0..=10 {
        for j in 0..=6 {
            for k in 0..=6 {
                out.push([i as f32 / 10.0, j as f32 / 6.0, k as f32 / 6.0]);
            }
        }
    }
    // Exactly on the pivots, and just below them.
    for p in [101u16, 212, 337, 469, 608, 752, 895] {
        let v = f32::from(p) / 1023.0;
        out.push([v, 0.5, 0.5]);
        out.push([v - 1e-4, 0.25, 0.75]);
    }
    out
}

fn assert_matches_reference(rpu: &RpuWriter, reshape: &DoviReshape) {
    for sig in sample_grid() {
        let want = reference(rpu, sig.map(f64::from));
        let got = reshape.apply(sig);
        let packed = eval_packed(reshape.gpu_data(), sig);
        for c in 0..3 {
            assert!(
                (f64::from(got[c]) - want[c]).abs() < 2e-5,
                "component {c} at {sig:?}: {} vs {}",
                got[c],
                want[c]
            );
            assert!(
                (packed[c] - got[c]).abs() < 1e-5,
                "packed component {c} at {sig:?}: {} vs {}",
                packed[c],
                got[c]
            );
        }
    }
}

#[test]
fn polynomial_and_mmr_curves_parse_and_reshape_like_the_reference() {
    let rpu = profile5_typical();
    let parsed = RpuParser::new().parse(&rpu.nal()).unwrap();
    assert_eq!(parsed.header.guessed_profile(), 5);
    let luma = &parsed.mapping.curves[0];
    assert_eq!(luma.pivots, [0, 101, 212, 337, 469, 608, 752, 895, 1023]);
    assert_eq!(luma.pieces.len(), 8);
    let WPiece::Poly(k) = &rpu.curves[0].pieces[3] else {
        unreachable!()
    };
    assert_eq!(
        luma.pieces[3],
        ReshapePiece::Polynomial {
            order: 2,
            coef: [k[0].value(), k[1].value(), k[2].value()]
        }
    );
    let ReshapePiece::Mmr {
        order,
        constant,
        coef,
    } = &parsed.mapping.curves[2].pieces[0]
    else {
        panic!("chroma is MMR");
    };
    assert_eq!(*order, 3);
    assert!((constant - 0.51).abs() < 1e-6);
    assert!((coef[0][0] - 0.031).abs() < 1e-6);
    assert!((coef[2][1] + 0.0451).abs() < 1e-6);
    assert_eq!(parsed.dm.as_ref().unwrap().source_max_pq, 3696);

    let reshape = parsed.reshape();
    assert_matches_reference(&rpu, &reshape);
    // The curves do something: mid grey moves.
    let out = reshape.apply([0.5, 0.5, 0.5]);
    assert!((out[0] - 0.5).abs() > 1e-3 && (out[1] - 0.5).abs() > 1e-3);
}

#[test]
fn the_renderers_test_rpu_parses_and_stays_near_identity() {
    let reshape = RpuParser::new()
        .parse(&p5_reshaping_nal())
        .unwrap()
        .reshape();
    for sig in sample_grid() {
        let out = reshape.apply(sig);
        let packed = eval_packed(reshape.gpu_data(), sig);
        for c in 0..3 {
            assert!((packed[c] - out[c]).abs() < 1e-6, "{packed:?} vs {out:?}");
            assert!((out[c] - sig[c]).abs() < 0.1, "{sig:?} -> {out:?}");
        }
    }
}

#[test]
fn mixed_pieces_and_linear_interpolation() {
    let rpu = RpuWriter {
        curves: [
            WCurve {
                pivots: vec![0, 300, 700, 1023],
                pieces: vec![
                    WPiece::Lin(Some(Fx::of(0.01)), Fx::of(0.25)),
                    WPiece::Lin(None, Fx::of(0.8)),
                    WPiece::Poly(vec![Fx::of(0.1), Fx::of(0.9)]),
                ],
            },
            WCurve {
                pivots: vec![0, 512, 1023],
                pieces: vec![
                    WPiece::Poly(vec![Fx::of(0.02), Fx::of(0.95), Fx::of(0.01)]),
                    WPiece::Mmr(
                        Fx::of(0.49),
                        vec![[
                            Fx::of(0.01),
                            Fx::of(0.97),
                            Fx::of(-0.02),
                            Fx::of(0.0),
                            Fx::of(0.003),
                            Fx::of(0.0),
                            Fx::of(0.0),
                        ]],
                    ),
                ],
            },
            WCurve {
                pivots: vec![20, 1000],
                pieces: vec![WPiece::Mmr(
                    Fx::of(-0.01),
                    vec![
                        [
                            Fx::of(0.0),
                            Fx::of(0.02),
                            Fx::of(1.01),
                            Fx::of(0.0),
                            Fx::of(0.0),
                            Fx::of(-0.03),
                            Fx::of(0.0),
                        ],
                        [
                            Fx::of(0.0),
                            Fx::of(0.0),
                            Fx::of(-0.004),
                            Fx::of(0.0),
                            Fx::of(0.0),
                            Fx::of(0.0),
                            Fx::of(0.01),
                        ],
                    ],
                )],
            },
        ],
        ..Default::default()
    };
    let parsed = RpuParser::new().parse(&rpu.nal()).unwrap();
    assert_eq!(
        parsed.mapping.curves[0].pieces[1],
        ReshapePiece::LinearInterp {
            start: Fx::of(0.25).value(),
            end: Fx::of(0.8).value()
        }
    );
    assert_matches_reference(&rpu, &parsed.reshape());
    // The output clamp is the pivot range (20 / 1023 ..= 1000 / 1023).
    let out = parsed.reshape().apply([0.5, 0.0, 0.0]);
    assert!((out[2] - 20.0 / 1023.0).abs() < 1e-6);
}

#[test]
fn use_prev_vdr_rpu_reuses_the_stored_mapping() {
    let mut parser = RpuParser::new();
    let first = RpuWriter {
        rpu_id: 3,
        ..profile5_typical()
    };
    let a = parser.parse(&first.nal()).unwrap();
    // Neither sequence info nor mapping of its own.
    let again = RpuWriter {
        seq_info: false,
        use_prev: Some(3),
        ext_blocks: Some(vec![level1(0, 2000, 900)]),
        ..Default::default()
    };
    let b = parser.parse(&again.nal()).unwrap();
    assert!(Arc::ptr_eq(&a.mapping, &b.mapping));
    assert_eq!(b.header.bl_bit_depth, 10);
    assert_eq!(b.header.guessed_profile(), 5);
    assert_eq!(b.dm.as_ref().unwrap().level1.unwrap().max_pq, 2000);
    assert_eq!(b.reshape().gpu_data(), a.reshape().gpu_data());

    // An id never seen, or no sequence info yet, fails.
    let missing = RpuWriter {
        use_prev: Some(4),
        ..Default::default()
    };
    assert!(parser.parse(&missing.nal()).is_err());
    assert!(RpuParser::new().parse(&again.nal()).is_err());
    parser.reset();
    assert!(parser.parse(&again.nal()).is_err());
}

#[test]
fn extension_blocks_unknown_and_short_ones_are_skipped() {
    let mut l2 = BitWriter::default();
    for v in [2081u16, 2100, 2000, 2048, 2048, 2048] {
        l2.put(u64::from(v), 12);
    }
    l2.put(((-3i32) as u32 & 0x1fff).into(), 13);
    l2.align();
    let mut l6 = BitWriter::default();
    for v in [4000u16, 50, 1200, 180] {
        l6.put(u64::from(v), 16);
    }
    let rpu = RpuWriter {
        ext_blocks: Some(vec![
            (255, vec![1, 2, 3, 4, 5, 6]),
            level1(10, 3000, 1500),
            (2, l2.bytes),
            (6, l6.bytes),
            // A block longer than its level's fields.
            (5, vec![0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff]),
        ]),
        ext_blocks_v4: vec![(3, vec![0x80, 0x08, 0x00, 0x80, 0x00]), (254, vec![0, 2])],
        ..Default::default()
    };
    let dm = RpuParser::new().parse(&rpu.nal()).unwrap().dm.unwrap();
    assert_eq!(dm.ext_block_levels, [255, 1, 2, 6, 5, 3, 254]);
    assert_eq!(dm.level1.unwrap().max_pq, 3000);
    assert_eq!(dm.level2[0].trim_offset, 2000);
    assert_eq!(dm.level2[0].ms_weight, -3);
    assert_eq!(dm.level5, Some(DmLevel5::default()));
    assert_eq!(dm.level6.unwrap().max_frame_average_light_level, 180);

    // Without DM metadata: the default offsets, no L1.
    let bare = RpuWriter {
        ext_blocks: None,
        ..Default::default()
    };
    let reshape = RpuParser::new().parse(&bare.nal()).unwrap().reshape();
    assert_eq!(reshape.nonlinear_offset, [0.0, 0.5, 0.5]);
    assert!(reshape.l1.is_none() && reshape.peak_nits().is_none());
    assert_eq!(reshape.gpu_data().len(), DOVI_GPU_VEC4S);
}

#[test]
fn profile_guesses() {
    let header = |profile: u8, full: bool, el_srf: bool, residual: bool, vdr: u8| RpuHeader {
        vdr_rpu_profile: profile,
        bl_video_full_range_flag: full,
        el_spatial_resampling_filter_flag: el_srf,
        disable_residual_flag: !residual,
        vdr_bit_depth: vdr,
        ..Default::default()
    };
    assert_eq!(header(0, true, false, false, 12).guessed_profile(), 5);
    assert_eq!(header(0, false, false, false, 12).guessed_profile(), 0);
    assert_eq!(header(1, false, false, false, 12).guessed_profile(), 8);
    assert_eq!(header(1, false, true, true, 12).guessed_profile(), 7);
    assert_eq!(header(1, false, true, true, 10).guessed_profile(), 4);
    assert_eq!(header(2, true, false, false, 12).guessed_profile(), 0);
}

fn packet(pts: f64, data: Vec<u8>) -> Packet {
    Packet {
        track_id: 1,
        kind: TrackKind::Video,
        pts_secs: pts,
        dts_secs: pts,
        duration_secs: 0.04,
        is_keyframe: false,
        data,
    }
}

/// A packet: a fake slice NAL unit and the RPU, length-prefixed (4 bytes)
/// or Annex B.
fn access_unit(rpu: &[u8], annexb: bool) -> Vec<u8> {
    let slice = [0x02u8, 0x01, 0xd0, 0x00, 0x00, 0x03, 0x01];
    let mut out = Vec::new();
    for nal in [&slice[..], rpu] {
        if annexb {
            out.extend([0, 0, 0, 1]);
        } else {
            out.extend((nal.len() as u32).to_be_bytes());
        }
        out.extend(nal);
    }
    out
}

#[test]
fn the_rpu_nal_is_found_in_both_packet_forms() {
    let rpu = hex(P5_LIBDOVI);
    assert_eq!(find_rpu_nal(&access_unit(&rpu, false), 4), Some(&rpu[..]));
    assert_eq!(find_rpu_nal(&access_unit(&rpu, true), 0), Some(&rpu[..]));
    // Annex B data on a track that says length-prefixed.
    assert_eq!(find_rpu_nal(&access_unit(&rpu, true), 4), Some(&rpu[..]));
    assert_eq!(find_rpu_nal(&[0, 0, 0, 3, 0x02, 0x01, 0xd0], 4), None);
}

#[test]
fn tracker_pairs_rpus_with_reordered_frames() {
    let mut track = VideoTrackInfo {
        track_id: 1,
        codec: VideoCodec::Hevc,
        width: 3840,
        height: 2160,
        fps: 24.0,
        timescale: 1000,
        duration_secs: 1.0,
        extra_data: Vec::new(),
        nal_length_size: 4,
        color_space: None,
        color_range: None,
        transfer: None,
        hdr_metadata: HdrMetadata::default(),
        sar: (1, 1),
        rotation_deg: 0,
        dolby_vision_profile: None,
        dolby_vision_base: None,
    };
    assert!(RpuTracker::for_track(&track).is_none());
    track.dolby_vision_profile = Some(5);
    let mut tracker = RpuTracker::for_track(&track).unwrap();
    // One RPU per frame, told apart by their L1 max.
    let rpu_for = |max: u16| {
        RpuWriter {
            ext_blocks: Some(vec![level1(0, max, 100)]),
            ..Default::default()
        }
        .nal()
    };
    let max_of = |r: &Arc<DoviReshape>| (r.l1.unwrap().max_pq * 4095.0).round() as u16;
    // Decode order I P B: presentation 0, 0.08, 0.04.
    for (pts, max) in [(0.0, 1000), (0.08, 3000), (0.04, 2000)] {
        tracker.push_packet(&packet(pts, access_unit(&rpu_for(max), false)));
    }
    // Offering a packet again (the decoder had no room) changes nothing.
    tracker.push_packet(&packet(0.04, access_unit(&rpu_for(2000), false)));
    assert_eq!(tracker.pending.len(), 3);
    // Frames come out in presentation order, with microsecond times.
    assert_eq!(max_of(&tracker.take(0.0).unwrap()), 1000);
    assert_eq!(max_of(&tracker.take(0.040_000_4).unwrap()), 2000);
    assert_eq!(max_of(&tracker.take(0.08).unwrap()), 3000);
    // A frame without an RPU of its own keeps the last one.
    assert_eq!(max_of(&tracker.take(0.12).unwrap()), 3000);
    // A broken RPU is skipped.
    let mut broken = rpu_for(500);
    let n = broken.len();
    broken[n - 3] ^= 1;
    tracker.push_packet(&packet(0.16, access_unit(&broken, false)));
    assert_eq!(max_of(&tracker.take(0.16).unwrap()), 3000);

    tracker.reset();
    assert!(tracker.take(0.2).is_none());
    // Bounded: frames that never come out do not pile up.
    for i in 0..(MAX_PENDING + 10) {
        tracker.push_packet(&packet(i as f64, access_unit(&rpu_for(100), false)));
    }
    assert_eq!(tracker.pending.len(), MAX_PENDING);
}

#[test]
fn two_layer_rpus_become_single_layer_ones() {
    let mut p = RpuParser::new();
    // Byte for byte what dovi_tool writes.
    assert_eq!(p.to_profile81(&hex(P7_MEL)).unwrap(), hex(P7_MEL_AS_81));

    let fel = RpuParser::new().parse(&hex(P7_FEL)).unwrap();
    assert_eq!(fel.header.guessed_profile(), 7);
    let single = p.to_profile81(&hex(P7_FEL)).unwrap();
    let single = RpuParser::new().parse(&single).unwrap();
    assert_eq!(single.header.guessed_profile(), 8);
    assert!(single.mapping.nlq.is_none());
    // Its curves were made for the residual that is gone.
    let reshape = single.reshape();
    for x in [0.0, 0.3, 1.0] {
        assert_eq!(reshape.apply([x; 3]), [x; 3]);
    }
    let (was, is) = (fel.dm.unwrap(), single.dm.unwrap());
    let of_a_p81 = RpuParser::new().parse(&hex(P7_MEL_AS_81)).unwrap();
    assert_eq!(is.ycc_to_rgb_coef, of_a_p81.dm.unwrap().ycc_to_rgb_coef);
    assert_eq!(is.source_max_pq, was.source_max_pq);
    assert_eq!(is.ext_block_levels, was.ext_block_levels);
    assert_eq!((is.level1, is.level2), (was.level1, was.level2));
    assert_eq!((is.level5, is.level6), (was.level5, was.level6));

    // Others are left alone, and what is no RPU is refused.
    assert_eq!(p.to_profile81(&p81_rpu_nal()).unwrap(), p81_rpu_nal());
    assert!(p.to_profile81(&[0x7c, 1, 0x19, 9]).is_err());
}

#[test]
fn a_two_layer_access_unit_loses_its_second_layer() {
    let picture = [19 << 1, 1, 7];
    let rpu = hex(P7_MEL);
    let nals = [&picture[..], &[63 << 1, 1, 9, 9], &rpu, &[62 << 1, 1, 5]];
    assert!(has_rpu(&nals) && !has_rpu(&nals[..2]));
    // The broken one is left out.
    let one = SingleLayer::default().access_unit(&nals);
    assert_eq!(one, [picture.to_vec(), hex(P7_MEL_AS_81)]);
}

#[test]
fn damaged_side_data_does_not_panic() {
    for (what, nal) in [
        ("profile 5", hex(P5_LIBDOVI)),
        ("profile 5 with curves", p5_reshaping_nal()),
        ("profile 7", hex(P7_MEL)),
        ("profile 8.1", hex(P81_LIBDOVI)),
    ] {
        crate::robust::hammer(what, &nal, |bytes| {
            let mut parser = RpuParser::new();
            let _ = parser.to_profile81(&bytes);
            let Ok(rpu) = parser.parse(&bytes) else {
                return false;
            };
            let reshape = rpu.reshape();
            for v in [0.0, 0.3, 0.9999, 1.0, f32::NAN] {
                let _ = reshape.apply([v; 3]);
            }
            let _ = (reshape.peak_nits(), reshape.hdr_metadata());
            true
        });
    }
}
