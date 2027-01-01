//! The clips of the H.264 tests (`swdec/h264/tests.rs`), with an ffmpeg that has x264. What the tests expect of each is
//! said: the sum of its pictures as ffmpeg has them.
//!
//! No free encoder writes the two fields of a frame as pictures of their own, but they are the same bits as frames of
//! half the height: `fields.mkv` is two streams of x264's, whose slices get new headers. What is to be seen on it makes
//! no sense, and every decoder has to agree on it all the same. In the same way three streams without colour become
//! the planes of `apart.mkv`, and the slices of `switch.mkv` such that let one stream take over from another.
//!
//! What only video calls had, ffmpeg does not decode: `groups.mkv`, `parts.mkv` and `switch.mkv` are judged by the
//! reference software of the committee (JM 9.8, from www.itu.int/wftp3/av-arch/jvt-site), whose encoder made the first
//! two. Where its `lencod` and `ldecod` are not on the PATH, these three are left as they are.

use std::path::Path;
use std::process::{Command, Stdio};

use veylo_base::ensure;
use veylo_base::error::{Context, Result};

use super::bits::Bits;
use super::ffmpeg;
use super::sums::{packed, sum, Shape};

/// A picture with noise in it, so that there is something to say of each part.
fn source(size: &str, noise: i32) -> String {
    format!("testsrc2=size={size}:rate=25,noise=alls={noise}:allf=t")
}
/// (Without the words x264 says of itself.)
const WITHOUT_WORDS: &str = "filter_units=remove_types=6";
const BARE: &[&str] = &["-f", "h264", "-"];
fn encode(size: &str, frames: i32, params: &str, format: &str, to: &[&str]) -> Result<Vec<u8>> {
    let (source, frames) = (source(size, 12), frames.to_string());
    let params = format!("threads=1:{params}");
    let read = [
        "-f",
        "lavfi",
        "-i",
        &source,
        "-frames:v",
        &frames,
        "-pix_fmt",
        format,
    ];
    let how = [
        "-c:v",
        "libx264",
        "-x264-params",
        &params,
        "-bsf:v",
        WITHOUT_WORDS,
    ];
    ffmpeg(&[&read[..], &how, to].concat(), b"")
}

/// Reads bits; behind the end there are zeros.
struct Reader {
    bits: Vec<bool>,
    at: usize,
}
impl Reader {
    fn new(data: &[u8]) -> Self {
        let bits = data
            .iter()
            .flat_map(|byte| (0..8).rev().map(move |at| byte >> at & 1 == 1));
        let bits = bits.collect();
        Self { bits, at: 0 }
    }
    fn u(&mut self, many: usize) -> i32 {
        let v = (self.at..self.at + many).fold(0, |v, at| {
            v << 1 | i32::from(self.bits.get(at) == Some(&true))
        });
        self.at += many;
        v
    }
    fn flag(&mut self) -> bool {
        self.u(1) == 1
    }
    fn ue(&mut self) -> i32 {
        let zeros = self.bits[self.at..]
            .iter()
            .position(|bit| *bit)
            .unwrap_or(0);
        self.at += zeros;
        self.u(zeros + 1) - 1
    }
    fn se(&mut self) -> i32 {
        let v = self.ue();
        if v % 2 == 1 {
            (v + 1) / 2
        } else {
            -v / 2
        }
    }
}
impl Bits {
    fn ue(&mut self, v: i32) {
        let long = 32 - (v as u32 + 1).leading_zeros();
        self.put(2 * long - 1, i64::from(v) + 1);
    }
    fn se(&mut self, v: i32) {
        self.ue(if v > 0 { 2 * v - 1 } else { -2 * v });
    }
}
/// The units of a stream.
fn units(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while let Some(found) = crate::bytes::find(stream, &[0, 0, 1], at) {
        starts.push(found + 3);
        at = found + 3;
    }
    let ends = starts
        .iter()
        .skip(1)
        .map(|start| start - 3)
        .chain([stream.len()]);
    let unit = |(from, to): (usize, usize)| {
        let unit = &stream[from..to];
        let long = unit
            .iter()
            .rposition(|byte| *byte != 0)
            .map_or(0, |last| last + 1);
        &unit[..long]
    };
    starts.iter().copied().zip(ends).map(unit).collect()
}
/// A unit without the bytes that only keep starts from being found in it.
fn plain(unit: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for byte in unit {
        if *byte == 3 && out.len() > 2 && out.ends_with(&[0, 0]) {
            // (The next two zeros count anew: so this is not one of them.)
            continue;
        }
        out.push(*byte);
    }
    out
}
const START: [u8; 4] = [0, 0, 0, 1];
/// A unit of these bits, with what ends it.
fn unit(head: u8, mut bits: Bits) -> Vec<u8> {
    bits.flag(true);
    bits.whole();
    let mut out = START.to_vec();
    out.push(head);
    let mut zeros = 0;
    for byte in bits.bytes() {
        if zeros == 2 && byte <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        out.push(byte);
    }
    out
}

const P: i32 = 0;
const B: i32 = 1;
const I: i32 = 2;
const SP: i32 = 3;
const SI: i32 = 4;
/// What it becomes, whether it takes over from another stream, and how much coarser its second quantiser is.
type Switch = (i32, bool, i32);

/// What the units before the pictures say that one has to know to read a slice.
#[derive(Clone, Copy)]
struct Known {
    number_bits: usize,
    order_bits: usize,
    refs: [i32; 2],
}
impl Known {
    /// Reads the head of a stream of x264's, and gives the second unit of it, too.
    fn read<'a>(all: &[&'a [u8]], is_grey: bool) -> Result<(Self, &'a [u8])> {
        let one = |kind: u8| {
            all.iter()
                .copied()
                .find(|unit| unit.first().is_some_and(|head| head & 31 == kind))
        };
        let (first, second) = (one(7).context("no head")?, one(8).context("no head")?);
        let (first, pps) = (plain(first), plain(second));
        let mut b = Reader::new(&first[4..]);
        b.ue();
        if first[1] >= 100 {
            ensure!(b.ue() == 0 || !is_grey, "no colour");
            b.ue();
            b.ue();
            b.u(2);
        }
        let number_bits = b.ue() as usize + 4;
        let order_bits = if b.ue() == 0 { b.ue() as usize + 4 } else { 0 };
        let mut b = Reader::new(&pps[1..]);
        b.ue();
        b.ue();
        b.u(2);
        b.ue();
        let refs = [b.ue() + 1, b.ue() + 1];
        Ok((
            Self {
                number_bits,
                order_bits,
                refs,
            },
            second,
        ))
    }
}
/// A slice of x264's in variable-length codes: what its header says, and the bits after it.
#[derive(Clone)]
struct Slice {
    first: i32,
    kind: i32,
    spatial: bool,
    refs: [i32; 2],
    qp: i32,
    edges: i32,
    offsets: [i32; 2],
    data: Vec<bool>,
}
/// How one is written again.
#[derive(Clone, Copy, Default)]
struct Way {
    /// Others are made from it.
    is_kept: bool,
    number: i32,
    order: i32,
    /// The field it is; `None` for a whole frame.
    field: Option<i32>,
    /// The stream may have some.
    has_fields: bool,
    /// The plane it is of, where each is made by itself.
    apart: Option<i32>,
    switch: Option<Switch>,
}
impl Slice {
    fn read(unit: &[u8], known: Known) -> Result<Self> {
        let is_idr = unit[0] & 31 == 5;
        let mut b = Reader::new(&plain(unit)[1..]);
        let (first, kind) = (b.ue(), b.ue() % 5);
        b.ue();
        b.u(known.number_bits);
        if is_idr {
            b.ue();
        }
        b.u(known.order_bits);
        let spatial = kind == B && b.flag();
        let mut refs = known.refs;
        if kind != I {
            if b.flag() {
                refs[0] = b.ue() + 1;
                if kind == B {
                    refs[1] = b.ue() + 1;
                }
            }
            for _ in 0..1 + i32::from(kind == B) {
                ensure!(!b.flag(), "a list in another order");
            }
        }
        if unit[0] >> 5 != 0 {
            if is_idr {
                b.u(2);
            } else {
                ensure!(!b.flag(), "a slice with marks");
            }
        }
        let (qp, edges) = (b.se(), b.ue());
        let offsets = if edges != 1 { [b.se(), b.se()] } else { [0; 2] };
        let end = b
            .bits
            .iter()
            .rposition(|bit| *bit)
            .context("an empty slice")?;
        let data = b.bits[b.at..end].to_vec();
        Ok(Self {
            first,
            kind,
            spatial,
            refs,
            qp,
            edges,
            offsets,
            data,
        })
    }
    fn write(&self, way: Way) -> Vec<u8> {
        let is_idr = way.number == 0 && way.field != Some(1);
        let kind = way.switch.map_or(self.kind, |(kind, ..)| kind);
        let mut b = Bits::default();
        b.ue(self.first);
        b.ue(kind);
        b.ue(0);
        if let Some(plane) = way.apart {
            b.put(2, plane.into());
        }
        b.put(4, (way.number % 16).into());
        if way.has_fields {
            b.flag(way.field.is_some());
            if let Some(field) = way.field {
                b.put(1, field.into());
            }
        }
        if is_idr {
            b.ue(0);
        }
        b.put(6, (way.order % 64).into());
        if self.kind == B {
            b.flag(self.spatial);
        }
        if self.kind != I {
            b.flag(true);
            b.ue(self.refs[0] - 1);
            if self.kind == B {
                b.ue(self.refs[1] - 1);
            }
            // (Each list is in its plain order.)
            b.put(1 + u32::from(self.kind == B), 0);
        }
        if way.is_kept {
            b.put(if is_idr { 2 } else { 1 }, 0);
        }
        b.se(self.qp);
        if let Some((kind, takes_over, coarser)) = way.switch {
            if kind == SP {
                b.flag(takes_over);
            }
            b.se(coarser);
        }
        b.ue(self.edges);
        if self.edges != 1 {
            self.offsets.iter().for_each(|offset| b.se(*offset));
        }
        if kind == SI {
            // Its one macroblock: in parts becomes the kind that only such slices have, the others count on.
            let mut data = Reader {
                bits: self.data.clone(),
                at: 0,
            };
            let v = data.ue();
            b.ue(v + i32::from(v > 0));
            b.all.extend(&self.data[data.at..]);
        } else {
            b.all.extend(&self.data);
        }
        let kept = if way.is_kept { 0x60 } else { 0 };
        unit(kept | if is_idr { 5 } else { 1 }, b)
    }
}
fn slices(units: &[&[u8]], known: Known) -> Result<Vec<Slice>> {
    let pictures = units
        .iter()
        .filter(|unit| matches!(unit.first().map(|head| head & 31), Some(1 | 5)));
    pictures.map(|unit| Slice::read(unit, known)).collect()
}
/// What a stream says first: its profile, and in exponential codes and bits what it is like.
fn head(profile: i64, colour: Option<i32>, says: &dyn Fn(&mut Bits)) -> Vec<u8> {
    let mut b = Bits::default();
    b.put(8, profile);
    b.put(8, 0);
    b.put(8, 30);
    b.ue(0);
    if let Some(colour) = colour {
        b.ue(colour);
        if colour == 3 {
            b.flag(true);
        }
        b.ue(0);
        b.ue(0);
        b.put(2, 0);
    }
    says(&mut b);
    unit(0x67, b)
}

/// Pictures of two fields, and whole ones between them, that are made from each other.
fn fields() -> Result<Vec<u8>> {
    const COMMON: &str =
        "cabac=0:weightp=0:weightb=1:scenecut=0:keyint=99:b-adapt=0:b-pyramid=none:aud=0:\
                          8x8dct=1:partitions=all:crf=24:subme=7:ref=2:";
    const DIRECT: [&str; 2] = ["spatial", "temporal"];
    // By their size and how they are made, and then the key ones, the others, and those between.
    let mut streams: Vec<[[Vec<Slice>; 3]; 2]> = Vec::new();
    let mut second = Vec::new();
    for size in ["64x32", "64x64"] {
        let both = DIRECT.map(|direct| -> Result<[Vec<Slice>; 3]> {
            let params = format!("{COMMON}bframes=2:direct={direct}");
            let stream = encode(size, 13, &params, "yuv420p", BARE)?;
            let units = units(&stream);
            let (known, pps) = Known::read(&units, false)?;
            second = pps.to_vec();
            let all = slices(&units, known)?;
            Ok([I, P, B].map(|kind| {
                all.iter()
                    .filter(|slice| slice.kind == kind)
                    .cloned()
                    .collect()
            }))
        });
        let [spatial, temporal] = both;
        streams.push([spatial?, temporal?]);
    }
    let mut out = head(100, Some(1), &|b| {
        b.ue(0);
        b.ue(0);
        b.ue(2);
        b.ue(3);
        b.flag(false);
        b.ue(3);
        b.ue(1);
        for bit in [false, false, true, false] {
            b.flag(bit);
        }
        // It says how far its pictures are out of order.
        b.flag(true);
        b.put(8, 0);
        b.put(2, 3);
        for v in [0, 0, 10, 10, 2, 4] {
            b.ue(v);
        }
    });
    out.extend(START);
    out.extend(second);
    let mut number = 0;
    // How each is made, and when it is shown: kept for others (large letters) or not, of two fields or whole.
    const PICTURES: [(char, i32); 14] = [
        ('F', 0),
        ('F', 3),
        ('f', 1),
        ('w', 2),
        ('W', 6),
        ('f', 4),
        ('w', 5),
        ('F', 9),
        ('f', 7),
        ('f', 8),
        ('W', 10),
        ('F', 13),
        ('w', 11),
        ('f', 12),
    ];
    for (at, (kind, order)) in PICTURES.into_iter().enumerate() {
        let (direct, turn) = (at / 3 % 2, at + 1);
        let is_kept = kind.is_uppercase();
        let pick = |size: usize, of: usize| -> Result<&Slice> {
            let all = &streams[size][direct][of];
            let fits = all
                .iter()
                .filter(|slice| number > 0 || slice.kind == I || slice.refs[0] == 1);
            let fits: Vec<&Slice> = fits.collect();
            ensure!(!fits.is_empty(), "no slice fits");
            Ok(fits[turn % fits.len()])
        };
        let way = Way {
            is_kept,
            number,
            order: 4 * order,
            has_fields: true,
            ..Way::default()
        };
        if kind.eq_ignore_ascii_case(&'f') {
            for field in [0, 1] {
                let of = match (is_kept, number, field) {
                    (false, ..) => 2,
                    (true, 0, 0) => 0,
                    _ => 1,
                };
                let way = Way {
                    order: 4 * order + 2 * field,
                    field: Some(field),
                    ..way
                };
                out.extend(pick(0, of)?.write(way));
            }
        } else {
            out.extend(pick(1, if is_kept { 1 } else { 2 })?.write(way));
        }
        number += i32::from(is_kept);
    }
    Ok(out)
}

/// Green, blue and red, or any three planes that know nothing of each other: three streams in one. Its pictures.
fn planes_apart(to: &Path) -> Result<Vec<Vec<u8>>> {
    const PARAMS: &str =
        "threads=1:cabac=0:weightp=0:scenecut=0:keyint=99:bframes=0:aud=0:8x8dct=1:partitions=all:\
                          crf=26:ref=2";
    let (mut all, mut planes, mut second) = (Vec::new(), Vec::new(), Vec::new());
    for plane in ["g", "b", "r"] {
        let (source, one) = (
            source("64x64", 12),
            format!("format=gbrp,extractplanes={plane}"),
        );
        let read = ["-f", "lavfi", "-i", &source, "-frames:v", "6", "-vf", &one];
        let how = [
            "-c:v",
            "libx264",
            "-x264-params",
            PARAMS,
            "-bsf:v",
            WITHOUT_WORDS,
        ];
        let stream = ffmpeg(&[&read[..], &how, BARE].concat(), b"")?;
        let units = units(&stream);
        let (known, pps) = Known::read(&units, true)?;
        second = [&START, pps].concat();
        all.push(slices(&units, known)?);
        let grey = [
            "-f", "h264", "-i", "-", "-pix_fmt", "gray", "-f", "rawvideo", "-",
        ];
        planes.push(ffmpeg(&grey, &stream)?);
    }
    // High 4:4:4 Predictive, 8 bits, each plane by itself; frames whose order is that of their numbers.
    let mut head = head(244, Some(3), &plain_frames);
    head.extend(second);
    let packets = (0..6).map(|at| {
        let one = |plane: usize| {
            let (number, apart) = (at as i32, Some(plane as i32));
            all[plane][at].write(Way {
                is_kept: true,
                number,
                order: 2 * number,
                apart,
                ..Way::default()
            })
        };
        [one(0), one(1), one(2)].concat()
    });
    let packets: Vec<Vec<u8>> = packets.collect();
    matroska(&to.join("apart.mkv"), &head, &packets, None)?;
    let picture = |at: usize| {
        planes
            .iter()
            .flat_map(|plane| &plane[at * 4096..(at + 1) * 4096])
            .copied()
            .collect()
    };
    Ok((0..6).map(picture).collect())
}
/// 64 by 64, no fields, and nothing out of order.
fn plain_frames(b: &mut Bits) {
    b.ue(0);
    b.ue(0);
    b.ue(2);
    b.ue(2);
    b.flag(false);
    b.ue(3);
    b.ue(3);
    for bit in [true, true, false, false] {
        b.flag(bit);
    }
}

/// P slices become SP, and I slices SI: the bits after their headers are the same. (That decoder takes luma of SI for
/// that of I: the sum of `still.mkv` in the tests is our own.) The pictures of the first.
fn switching(to: &Path) -> Result<Vec<Vec<u8>>> {
    // (Without `psy` chroma has the quantiser of luma: that decoder is wrong about another one here, against its own
    // encoder.)
    const PARAMS: &str =
        "cabac=0:weightp=0:scenecut=0:keyint=99:bframes=0:aud=0:8x8dct=0:partitions=all:crf=24:\
                          ref=2:psy=0:";
    let stream = |more: &str, frames| -> Result<(Vec<Vec<Slice>>, Vec<u8>)> {
        let stream = encode("64x64", frames, &format!("{PARAMS}{more}"), "yuv420p", BARE)?;
        let units = units(&stream);
        let (known, pps) = Known::read(&units, false)?;
        let mut pictures: Vec<Vec<Slice>> = Vec::new();
        for slice in slices(&units, known)? {
            if slice.first == 0 {
                pictures.push(Vec::new());
            }
            pictures
                .last_mut()
                .context("a slice of no picture")?
                .push(slice);
        }
        Ok((pictures, pps.to_vec()))
    };
    let (moving, pps) = stream("slices=2", 8)?;
    let (still, _) = stream("slice-max-mbs=1:keyint=1", 2)?;
    // The Extended profile.
    let mut head = head(88, None, &plain_frames);
    head.extend(START);
    head.extend(pps);
    let write = |slices: &[Slice], number: i32, switch| -> Vec<u8> {
        let way = Way {
            is_kept: true,
            number,
            order: 2 * number,
            switch,
            ..Way::default()
        };
        slices.iter().flat_map(|slice| slice.write(way)).collect()
    };
    // How each is made: as it is, for others to take over from it, or taking over.
    const WAYS: [Option<Switch>; 8] = [
        None,
        Some((SP, false, 4)),
        None,
        Some((SP, true, -3)),
        Some((SP, false, 9)),
        None,
        Some((SP, true, 0)),
        Some((SP, false, -9)),
    ];
    let packets = WAYS.iter().zip(&moving).enumerate();
    let packets = packets.map(|(at, (way, slices))| write(slices, at as i32, *way));
    let packets: Vec<Vec<u8>> = packets.collect();
    matroska(&to.join("switch.mkv"), &head, &packets, None)?;
    // From itself alone.
    let alone = [
        write(&moving[0], 0, None),
        write(&still[1], 1, Some((SI, true, 2))),
    ];
    matroska(&to.join("still.mkv"), &head, &alone, None)?;
    judged(&[head, packets.concat()].concat())
}

fn run(program: &str, with: &[&str], at: &Path) -> Result<()> {
    let done = Command::new(program)
        .args(with)
        .current_dir(at)
        .stdout(Stdio::null())
        .status();
    let done = done.with_context(|| program.to_owned())?;
    ensure!(done.success(), "{program} ended with {done}");
    Ok(())
}
/// A stream of the committee's encoder: its Extended profile, with these settings besides. Its pictures.
fn reference(to: &Path, frames: i32, more: &[(&str, i32)], groups: &[i32]) -> Result<Vec<Vec<u8>>> {
    const BASE: [(&str, &str); 23] = [
        ("InputFile", "\"s.yuv\""),
        ("SourceWidth", "64"),
        ("SourceHeight", "64"),
        ("ReconFile", "\"r.yuv\""),
        ("OutputFile", "\"o.264\""),
        ("TraceFile", "\"t.txt\""),
        ("LeakyBucketRateFile", "\"l.cfg\""),
        ("LeakyBucketParamFile", "\"p.cfg\""),
        ("ProfileIDC", "88"),
        ("LevelIDC", "30"),
        ("SearchRange", "8"),
        ("NumberReferenceFrames", "3"),
        ("UseHadamard", "1"),
        ("SliceArgument", "50"),
        ("RDOptimization", "1"),
        ("DirectInferenceFlag", "1"),
        ("SymbolMode", "0"),
        ("QPISlice", "27"),
        ("QPPSlice", "27"),
        ("QPBSlice", "29"),
        ("FrameRate", "25.0"),
        ("SliceGroupConfigFileName", "\"g.cfg\""),
        ("LoopFilterParametersFlag", "1"),
    ];
    let folder = veylo_base::temp::folder()?;
    let at = folder.path();
    let (film, yuv) = (
        source("64x64", 8),
        at.join("s.yuv").to_string_lossy().into_owned(),
    );
    let read = [
        "-f",
        "lavfi",
        "-i",
        &film,
        "-frames:v",
        "20",
        "-pix_fmt",
        "yuv420p",
        "-f",
        "rawvideo",
    ];
    ffmpeg(&[&read[..], &[&yuv]].concat(), b"")?;
    let lines = |numbers: &[i32]| {
        numbers
            .iter()
            .map(|number| format!("{number}\n"))
            .collect::<String>()
    };
    std::fs::write(at.join("g.cfg"), lines(groups))?;
    let mut says = format!(
        "FramesToBeEncoded = {frames}\nLoopFilterAlphaC0Offset = 1\nLoopFilterBetaOffset = -1\n"
    );
    for (name, value) in BASE
        .iter()
        .filter(|(name, _)| !more.iter().any(|(more, _)| more == name))
    {
        says += &format!("{name} = {value}\n");
    }
    for way in ["16x16", "16x8", "8x16", "8x8", "8x4", "4x8", "4x4"] {
        says += &format!("InterSearch{way} = 1\n");
    }
    for (name, value) in more {
        says += &format!("{name} = {value}\n");
    }
    std::fs::write(at.join("e.cfg"), says)?;
    run("lencod", &["-d", "e.cfg"], at)?;
    let stream = std::fs::read(at.join("o.264"))?;

    let (mut head, mut packets, mut orders) = (Vec::new(), Vec::<Vec<u8>>::new(), Vec::new());
    let (mut bits, mut frames_only, mut has_fields, mut last) = ([0; 2], true, false, None);
    for unit in units(&stream) {
        let whole = [&START, unit].concat();
        let mut b = Reader::new(&plain(unit)[1..unit.len().min(40)]);
        match unit[0] & 31 {
            kind @ (7 | 8) => {
                head.extend(whole);
                if kind == 7 {
                    b.u(24);
                    b.ue();
                    bits[0] = b.ue() as usize + 4;
                    ensure!(b.ue() == 0, "an order of another kind");
                    bits[1] = b.ue() as usize + 4;
                    b.ue();
                    b.u(1);
                    b.ue();
                    b.ue();
                    frames_only = b.flag();
                }
                continue;
            }
            kind @ (1 | 2 | 5) => {
                b.ue();
                b.ue();
                b.ue();
                let number = b.u(bits[0]);
                let field = if !frames_only && b.flag() {
                    1 + b.u(1)
                } else {
                    0
                };
                let key = if kind == 5 { b.ue() } else { -1 };
                let now = Some((number, field, key, b.u(bits[1])));
                if now != last {
                    packets.push(Vec::new());
                    orders.extend(now.map(|now| now.3));
                    has_fields |= field != 0;
                }
                last = now;
            }
            _ => {}
        }
        packets.last_mut().context("no picture")?.extend(whole);
    }
    // (Each at its turn: there is one key picture, and its order begins anew nowhere.)
    let mut sorted = orders.clone();
    sorted.sort_unstable();
    let turns = orders
        .iter()
        .map(|order| sorted.iter().position(|one| one == order).unwrap_or(0));
    let turns: Vec<usize> = turns.collect();
    matroska(to, &head, &packets, (!has_fields).then_some(&turns))?;
    judged(&stream)
}
/// Its pictures as the committee's decoder has them.
fn judged(stream: &[u8]) -> Result<Vec<Vec<u8>>> {
    let folder = veylo_base::temp::folder()?;
    let at = folder.path();
    std::fs::write(at.join("i.264"), stream)?;
    let says = [
        "i.264", "o.yuv", "none.yuv", "1", "0", "0", "2", "500000", "104000", "73000", "none.cfg",
    ];
    std::fs::write(
        at.join("d.cfg"),
        says.map(|word| format!("{word} .\n")).concat(),
    )?;
    run("ldecod", &["d.cfg"], at)?;
    let raw = std::fs::read(at.join("o.yuv"))?;
    Ok(raw.chunks(64 * 64 * 3 / 2).map(<[u8]>::to_vec).collect())
}

/// A file with a packet for each picture, 25 a second, in the order they are read unless `turns` says when it is each
/// one's.
fn matroska(to: &Path, head: &[u8], packets: &[Vec<u8>], turns: Option<&Vec<usize>>) -> Result<()> {
    const SIZE: u64 = 64;
    fn element(name: u32, body: &[u8]) -> Vec<u8> {
        let name = name.to_be_bytes();
        let from = name.iter().position(|byte| *byte != 0).unwrap_or(0);
        [
            &name[from..],
            &(body.len() as u64 | 1 << 56).to_be_bytes(),
            body,
        ]
        .concat()
    }
    let number = |name, v: u64| element(name, &v.to_be_bytes());
    let video = element(0xe0, &[number(0xb0, SIZE), number(0xba, SIZE)].concat());
    let track = [
        number(0xd7, 1),
        number(0x73c5, 1),
        number(0x83, 1),
        number(0x23_e383, 40_000_000),
        element(0x86, b"V_MPEG4/ISO/AVC"),
        element(0x63a2, head),
        video,
    ];
    let about = [
        number(0x2a_d7b1, 1_000_000),
        element(0x4d80, b"x"),
        element(0x5741, b"x"),
    ];
    let mut body = element(0x1549_a966, &about.concat());
    body.extend(element(0x1654_ae6b, &element(0xae, &track.concat())));
    for (at, packet) in packets.iter().enumerate() {
        let key = if at == 0 { 0x80 } else { 0 };
        let block = [&[0x81, 0, 0, key], &packet[..]].concat();
        let turn = turns.map_or(at, |turns| turns[at]) as u64;
        let cluster = [number(0xe7, turn * 40), element(0xa3, &block)];
        body.extend(element(0x1f43_b675, &cluster.concat()));
    }
    let kind = [
        number(0x4286, 1),
        number(0x42f7, 1),
        number(0x42f2, 4),
        number(0x42f3, 8),
        element(0x4282, b"matroska"),
        number(0x4287, 4),
        number(0x4285, 2),
    ];
    let whole = [
        element(0x1a45_dfa3, &kind.concat()),
        element(0x1853_8067, &body),
    ];
    Ok(std::fs::write(to, whole.concat())?)
}

pub fn make(to: &Path) -> Result<()> {
    let clip = |name: &str, size: &str, frames, params: &str, format: &str| -> Result<()> {
        let to = to
            .join(name)
            .with_extension("mkv")
            .to_string_lossy()
            .into_owned();
        encode(
            size,
            frames,
            params,
            format,
            &["-fflags", "+bitexact", "-map_metadata", "-1", &to],
        )?;
        Ok(())
    };
    clip(
        "frames",
        "80x64",
        14,
        "crf=24:8x8dct=1:bframes=3:b-pyramid=normal:ref=3:weightp=2:direct=auto:partitions=all:cqm=jvt",
        "yuv420p",
    )?;
    clip(
        "pairs",
        "64x64",
        12,
        "crf=24:interlaced=1:8x8dct=1:bframes=2:ref=2:direct=temporal:partitions=all",
        "yuv420p",
    )?;
    clip(
        "deep",
        "64x64",
        10,
        "crf=24:interlaced=1:cabac=0:bframes=2:ref=2:direct=spatial:constrained-intra=1:slices=2",
        "yuv420p10le",
    )?;
    let file = to.join("fields.mkv").to_string_lossy().into_owned();
    let read = [
        "-f",
        "h264",
        "-framerate",
        "25",
        "-i",
        "-",
        "-c",
        "copy",
        "-bsf:v",
    ];
    let times = [
        "setts=dts=N*48000:pts=N*48000:duration=48000",
        "-fflags",
        "+bitexact",
        "-map_metadata",
        "-1",
        &file,
    ];
    ffmpeg(&[&read[..], &times].concat(), &fields()?)?;
    clip(
        "wide",
        "80x64",
        8,
        "crf=27:interlaced=1:8x8dct=1:bframes=2:ref=2:partitions=all",
        "yuv422p10le",
    )?;
    clip(
        "full",
        "80x64",
        8,
        "crf=27:8x8dct=1:bframes=2:ref=2:partitions=all",
        "yuv444p",
    )?;
    clip(
        "plain",
        "48x32",
        3,
        "qp=0:cabac=0:8x8dct=1:bframes=1:ref=2",
        "yuv444p",
    )?;
    for name in ["frames", "pairs", "fields", "deep", "wide", "full", "plain"] {
        super::say(&to.join(name).with_extension("mkv"))?;
    }
    let told = |name: &str, halved: [bool; 2], pictures: Vec<Vec<u8>>| {
        let shape = Shape {
            wide: 64,
            high: 64,
            halved,
            bits: 8,
        };
        let all: Vec<u8> = pictures
            .iter()
            .flat_map(|picture| packed(picture, shape))
            .collect();
        println!("{name} {} {:#x}", pictures.len(), sum(&all));
    };
    told("apart", [false; 2], planes_apart(to)?);
    let is_there = |program: &str| {
        let paths = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&paths).any(|path| path.join(program).is_file())
    };
    if !is_there("lencod") || !is_there("ldecod") {
        println!("no reference software: groups, parts, switch and still stay as they are");
        return Ok(());
    }
    // Four groups, by a map, in slices of three macroblocks at most.
    let groups = [
        ("NumberBFrames", 1),
        ("FrameSkip", 1),
        ("num_slice_groups_minus1", 3),
        ("slice_group_map_type", 6),
        ("SliceMode", 1),
        ("SliceArgument", 3),
        ("DirectModeType", 1),
    ];
    let map = [0, 1, 1, 2, 3, 0, 1, 2, 3, 3, 0, 1, 2, 2, 3, 0];
    told(
        "groups",
        [true; 2],
        reference(&to.join("groups.mkv"), 6, &groups, &map)?,
    );
    // A box that grows from the middle, in fields; coefficients come apart.
    let parts = [
        ("PicInterlace", 1),
        ("PartitionMode", 1),
        ("num_slice_groups_minus1", 1),
        ("slice_group_map_type", 3),
        ("slice_group_change_rate_minus1", 2),
        ("RandomIntraMBRefresh", 3),
        ("WeightedPrediction", 0),
    ];
    told(
        "parts",
        [true; 2],
        reference(&to.join("parts.mkv"), 7, &parts, &[])?,
    );
    told("switch", [true; 2], switching(to)?);
    Ok(())
}
