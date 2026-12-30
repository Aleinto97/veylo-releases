//! Streams drawn by lot: everything the standard has, also what no film at hand does. Their bits are those
//! this decoder can read, picked one macroblock after the other; whether it makes the right pictures of them
//! another one has to say.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::header::{Headers, Kind, Lines, Picture, Steps, FIELD, FRAME, SLICE};
use super::moves::Reference;
use super::picture::{make, shape_of, Own, Part, Plan, ENDS, STRICT};
use crate::robust::Rng;
use crate::swdec::bands::{Frame, Shelf};
use crate::swdec::codes::Bits;

/// What a stream says of all its pictures.
#[derive(Clone, Copy)]
pub(super) struct Set {
    pub size: [u32; 2],
    /// It is the advanced profile.
    pub advanced: bool,
    pub fields: bool,
    /// (By their places in the entry point: LOOPFILTER, FASTUVMC, EXTENDED_MV, VSTRANSFORM, OVERLAP,
    /// EXTENDED_DMV, REFDIST_FLAG.)
    pub smooth: bool,
    pub fast: bool,
    pub far: bool,
    pub parts: bool,
    pub lapped: bool,
    pub farther: bool,
    pub apart: bool,
    pub steps: u32,
    pub quantiser: u32,
    /// RANGERED, or TFF and RFF.
    pub reduced: bool,
    pub again: bool,
    /// The largest quantiser of a picture.
    pub most: u8,
    /// Every so many-th row a slice begins.
    pub slices: usize,
}

/// Bits, the first one the highest.
#[derive(Clone, Default)]
struct Put(Vec<u8>, usize);
impl Put {
    fn bits(&mut self, v: u32, many: u32) -> &mut Self {
        for i in (0..many).rev() {
            if self.1 % 8 == 0 {
                self.0.push(0);
            }
            let last = self.0.last_mut().expect("a byte");
            *last |= ((v >> i & 1) as u8) << (7 - self.1 % 8);
            self.1 += 1;
        }
        self
    }
    fn flag(&mut self, v: bool) -> &mut Self {
        self.bits(v.into(), 1)
    }
}
/// The first bits of some, up to `at`, and what ends them in the advanced profile.
fn ended(data: &[u8], at: usize, advanced: bool) -> Vec<u8> {
    let mut out = data[..at / 8].to_vec();
    let left = at % 8;
    if left > 0 || advanced {
        let byte = if left > 0 { data[at / 8] } else { 0 };
        let byte = byte & !(0xFF >> left) as u8;
        out.push(if advanced { byte | 0x80 >> left } else { byte });
    }
    out
}
/// A unit with its start code, and with what keeps others from appearing in it.
fn unit(code: u8, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0, 0, 1, code];
    let mut zeros = 0;
    for &byte in data {
        if zeros > 1 && byte < 4 {
            out.push(3);
            zeros = 0;
        }
        out.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    out
}

impl Set {
    /// The headers of the advanced profile, as units.
    pub fn units(&self) -> Vec<u8> {
        let mut bits = Put::default();
        bits.bits(3, 2).bits(3, 3).bits(1, 2).bits(0, 8).flag(false);
        for size in self.size {
            bits.bits(size / 2 - 1, 12);
        }
        bits.flag(self.again).flag(self.fields);
        // (Not counted, not hinted, reserved, not of one moment, nothing for show, no buffers.)
        bits.bits(0b00_1000, 6);
        let mut units = unit(0x0F, &ended(&bits.0, bits.1, true));
        let mut bits = Put::default();
        bits.bits(0b010, 3).flag(self.apart).flag(self.smooth);
        bits.flag(self.fast).flag(self.far).bits(self.steps, 2);
        bits.flag(self.parts)
            .flag(self.lapped)
            .bits(self.quantiser, 2)
            .flag(false);
        if self.far {
            bits.flag(self.farther);
        }
        bits.bits(0, 2);
        units.extend(unit(0x0E, &ended(&bits.0, bits.1, true)));
        units
    }
    /// The four bytes of the others.
    pub fn bytes(&self, between: bool) -> [u8; 4] {
        let mut bits = Put::default();
        bits.bits(4, 4).bits(0, 8).flag(self.smooth).bits(0b001, 3);
        bits.flag(self.fast).flag(self.far).bits(self.steps, 2);
        bits.flag(self.parts)
            .flag(false)
            .flag(self.lapped)
            .flag(false);
        bits.flag(self.reduced).bits(between.into(), 3);
        bits.bits(self.quantiser, 2).bits(0b01, 2);
        bits.0.try_into().expect("four bytes")
    }
    pub fn headers(&self) -> Headers {
        let size = self.size.map(|v| v as usize);
        if !self.advanced {
            return Headers::of_file(size, &self.bytes(true)).expect("four good bytes");
        }
        let mut headers = Headers::default();
        for unit in super::units(&self.units(), false) {
            headers.read(unit).expect("good headers");
        }
        headers
    }
}

/// What is drawn: a frame of a kind, or two fields of two.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Want {
    pub lines: Lines,
    pub kinds: [Kind; 2],
}
pub(super) struct Lot {
    pub set: Set,
    headers: Headers,
    rng: Rng,
    shelf: Arc<Shelf<u8>>,
    own: Own,
    /// The field that comes first in all frames.
    first: usize,
}
impl Lot {
    pub fn new(set: Set, seed: u64) -> Self {
        Self {
            set,
            headers: set.headers(),
            rng: Rng(seed * 2 + 1),
            shelf: Arc::default(),
            own: Own::default(),
            first: usize::from(set.again && seed & 1 > 0),
        }
    }
    fn some(&mut self, many: usize) -> Vec<u8> {
        (0..many).map(|_| (self.rng.next() >> 23) as u8).collect()
    }
    /// Bits that begin with a header `read` takes, and where that ends.
    fn header<T>(
        &mut self,
        read: impl Fn(&Headers, &mut Bits) -> Option<T>,
    ) -> (T, Vec<u8>, usize) {
        loop {
            let data = self.some(600);
            let mut bits = Bits::new(&data);
            if let Some(header) = read(&self.headers, &mut bits) {
                let at = bits.place();
                return (header, data, at);
            }
        }
    }
    /// A frame: a unit after the other, or, but for the advanced profile, its bytes.
    pub fn frame(&mut self, want: Want) -> Vec<u8> {
        let advanced = self.set.advanced;
        let (most, first) = (self.set.most, self.first);
        // (With large quantisers there are numbers that no stream has.)
        let good = |picture: &Picture| {
            let other = match picture.steps {
                Steps::Edges(_, q) | Steps::Two(q) => q,
                _ => 1,
            };
            picture.q <= most && other <= most + 3
        };
        let (picture, data, at) = self.header(|headers, bits| {
            let picture = headers.picture(bits).ok()?;
            let front = &picture.front;
            let same = (front.lines, front.kinds, front.first) == (want.lines, want.kinds, first);
            (good(&picture) && same).then_some(picture)
        });
        if !advanced {
            self.headers.halved = picture.halved;
        }
        let front = picture.front;
        let mut parts = vec![Part::new(picture, data, at)];
        let mut out = Vec::new();
        self.filled(&mut parts, FRAME, &mut out);
        if want.lines == Lines::Fields {
            let (picture, data, at) = self.header(|headers, bits| {
                let picture = headers.rest(bits, front, true).ok()?;
                good(&picture).then_some(picture)
            });
            parts.push(Part::new(picture, data, at));
            self.filled(&mut parts, FIELD, &mut out);
        }
        out
    }
    /// Draws the macroblocks of the last part until all of them can be read, and writes them.
    fn filled(&mut self, parts: &mut [Part], code: u8, out: &mut Vec<u8>) {
        let last = parts.len() - 1;
        let picture = parts[last].picture.clone();
        let rows = picture.blocks[1];
        let more = 1 + picture.blocks[0] * rows * 40;
        let (header, _, at) = parts[last].slices[0].clone();
        assert_eq!(header, 0);
        // Its slices: where they begin, and what they say themselves.
        let mut slices = vec![(0, std::mem::take(&mut parts[last].data), at)];
        if self.set.slices > 0 && self.set.advanced {
            for row in (self.set.slices..rows).step_by(self.set.slices) {
                let before = if last > 0 { rows } else { 0 };
                let data = self.some(600);
                let mut bits = Put::default();
                bits.bits((row + before) as u32, 9).flag(false);
                let mut all = bits.0.clone();
                all[1] |= data[1] & 0x3F;
                all.extend(&data[2..]);
                slices.push((row, all, bits.1));
            }
        }
        for slice in &mut slices {
            slice.1.extend(self.some(more));
        }
        loop {
            let part = &mut parts[last];
            part.data.clear();
            part.slices.clear();
            for (row, data, at) in &slices {
                part.add(*row, data, *at);
            }
            let ends = self.read(parts);
            let ends = &ends[ends.len() - slices.len()..];
            let mut sound = true;
            for ((_, data, _), (end, good)) in slices.iter_mut().zip(ends) {
                if *good {
                    continue;
                }
                sound = false;
                // What cannot be read is drawn once more.
                let from = end / 8;
                let keep = data[from] & !(0xFF >> (end % 8)) as u8;
                for byte in &mut data[from..] {
                    *byte = (self.rng.next() >> 23) as u8;
                }
                data[from] = keep | data[from] & (0xFF >> (end % 8)) as u8;
            }
            if sound {
                for (i, ((_, data, _), (end, _))) in slices.iter().zip(ends).enumerate() {
                    let data = ended(data, *end, self.set.advanced);
                    match (self.set.advanced, i) {
                        (false, _) => out.extend(data),
                        (true, 0) => out.extend(unit(code, &data)),
                        _ => out.extend(unit(SLICE, &data)),
                    }
                }
                return;
            }
        }
    }
    /// Reads all of them, and says how each slice ended.
    fn read(&mut self, parts: &[Part]) -> Vec<(usize, bool)> {
        let sequence = self.headers.sequence.expect("a good header");
        let entry = self.headers.entry.expect("another");
        let shape = shape_of(parts[0].picture.size, sequence.advanced);
        let rows = shape.high.div_ceil(32) * 2;
        let grey = || {
            let frame = Frame::new(shape, 1, rows, &self.shelf);
            frame.fill([8; 2], Vec::new);
            Some(Reference {
                frame: Arc::new(frame),
                lines: parts[0].picture.front.lines,
                lights: Default::default(),
                still: true,
                halves: [false; 2],
                distance: 1,
                reduced: false,
            })
        };
        let plan = Plan {
            advanced: sequence.advanced,
            entry,
            marked: false,
            parts: parts
                .iter()
                .map(|part| Part {
                    picture: part.picture.clone(),
                    data: part.data.clone(),
                    slices: part.slices.clone(),
                })
                .collect(),
            references: parts.iter().map(|_| [grey(), grey()]).collect(),
            first_light: None,
        };
        let frame = Frame::new(shape, 2, rows, &self.shelf);
        ENDS.with_borrow_mut(Vec::clear);
        STRICT.set(true);
        make(
            &frame,
            &plan,
            &mut self.own,
            &self.shelf,
            &AtomicBool::new(false),
        );
        STRICT.set(false);
        ENDS.with_borrow(Clone::clone)
    }
}

/// Writes streams for another decoder to be asked about, one for each set and seed, to the folder `VC1_LOT`
/// says: units one after the other, or a file as annex L has it.
#[test]
#[ignore = "writes files for another decoder"]
fn streams_for_others() {
    let folder = std::env::var("VC1_LOT").expect("a folder");
    let seeds: u64 = std::env::var("VC1_SEEDS").map_or(4, |v| v.parse().expect("a number"));
    let plain = Set {
        size: [176, 144],
        advanced: true,
        fields: false,
        smooth: false,
        fast: false,
        far: false,
        parts: true,
        lapped: false,
        farther: false,
        apart: false,
        steps: 0,
        quantiser: 0,
        reduced: false,
        again: false,
        most: 6,
        slices: 0,
    };
    // (ffmpeg mixes the motions of two fields that have half a row of macroblocks more than whole ones.)
    let two = Set {
        size: [176, 160],
        fields: true,
        ..plain
    };
    let frame = |lines: Lines, kind: Kind| Want {
        lines,
        kinds: [kind; 2],
    };
    use Kind::{After as P, Alone as BI, Between as B, Own as I};
    let _ = BI;
    let all = |lines: Lines| -> Vec<Want> {
        [I, P, P, B, B, P, B, BI, P, P]
            .map(|kind| frame(lines, kind))
            .into()
    };
    let fields = |kinds: &[[Kind; 2]]| -> Vec<Want> {
        kinds
            .iter()
            .map(|kinds| Want {
                lines: Lines::Fields,
                kinds: *kinds,
            })
            .collect()
    };
    let of_fields = fields(&[
        [I, I],
        [P, P],
        [B, B],
        [P, P],
        [B, B],
        [B, BI],
        [P, I],
        [BI, B],
        [P, P],
        [I, P],
        [P, P],
    ]);
    let mixed: Vec<Want> = all(Lines::All)[..5]
        .iter()
        .copied()
        .chain(of_fields[1..4].iter().copied())
        .chain(all(Lines::Woven)[1..6].iter().copied())
        .chain(of_fields[1..3].iter().copied())
        .collect();
    let sets: Vec<(&str, Set, Vec<Want>)> = vec![
        ("plain", plain, all(Lines::All)),
        (
            "smooth",
            Set {
                smooth: true,
                ..plain
            },
            all(Lines::All),
        ),
        (
            "fast",
            Set {
                smooth: true,
                fast: true,
                ..plain
            },
            all(Lines::All),
        ),
        (
            "far",
            Set {
                far: true,
                smooth: true,
                ..plain
            },
            all(Lines::All),
        ),
        (
            "steps",
            Set {
                steps: 1,
                smooth: true,
                ..plain
            },
            all(Lines::All),
        ),
        (
            "steps2",
            Set {
                steps: 2,
                smooth: true,
                quantiser: 1,
                ..plain
            },
            all(Lines::All),
        ),
        (
            "lapped",
            Set {
                lapped: true,
                smooth: true,
                most: 14,
                ..plain
            },
            all(Lines::All),
        ),
        (
            "slices",
            Set {
                lapped: true,
                smooth: true,
                most: 14,
                slices: 2,
                ..plain
            },
            all(Lines::All),
        ),
        (
            "whole",
            Set {
                parts: false,
                size: [180, 130],
                smooth: true,
                quantiser: 2,
                ..plain
            },
            all(Lines::All),
        ),
        (
            "woven",
            Set {
                fields: true,
                ..plain
            },
            all(Lines::Woven),
        ),
        (
            "wovens",
            Set {
                fields: true,
                smooth: true,
                ..plain
            },
            all(Lines::Woven),
        ),
        (
            "wovenf",
            Set {
                fields: true,
                smooth: true,
                far: true,
                farther: true,
                steps: 1,
                ..plain
            },
            all(Lines::Woven),
        ),
        (
            "wovenl",
            Set {
                fields: true,
                smooth: true,
                lapped: true,
                most: 14,
                slices: 3,
                ..plain
            },
            all(Lines::Woven),
        ),
        (
            "wovenh",
            Set {
                fields: true,
                smooth: true,
                size: [180, 148],
                ..plain
            },
            all(Lines::Woven),
        ),
        ("fields", two, of_fields.clone()),
        (
            "fieldss",
            Set {
                smooth: true,
                apart: true,
                ..two
            },
            of_fields.clone(),
        ),
        (
            "fieldsf",
            Set {
                smooth: true,
                far: true,
                farther: true,
                steps: 1,
                apart: true,
                ..two
            },
            of_fields.clone(),
        ),
        (
            "fieldsl",
            Set {
                smooth: true,
                lapped: true,
                most: 14,
                slices: 2,
                apart: true,
                ..two
            },
            of_fields.clone(),
        ),
        (
            "fieldst",
            Set {
                smooth: true,
                again: true,
                apart: true,
                fast: true,
                ..two
            },
            of_fields.clone(),
        ),
        (
            "fieldsh",
            Set {
                smooth: true,
                size: [180, 148],
                apart: true,
                ..two
            },
            of_fields.clone(),
        ),
        (
            "mixed",
            Set {
                smooth: true,
                apart: true,
                ..two
            },
            mixed,
        ),
        (
            "main",
            Set {
                advanced: false,
                ..plain
            },
            all(Lines::All),
        ),
        (
            "mains",
            Set {
                advanced: false,
                smooth: true,
                fast: true,
                ..plain
            },
            all(Lines::All),
        ),
        (
            "mainf",
            Set {
                advanced: false,
                smooth: true,
                far: true,
                steps: 1,
                size: [180, 130],
                ..plain
            },
            all(Lines::All),
        ),
        (
            "mainl",
            Set {
                advanced: false,
                smooth: true,
                lapped: true,
                most: 14,
                ..plain
            },
            all(Lines::All),
        ),
        (
            "mainr",
            Set {
                advanced: false,
                smooth: true,
                reduced: true,
                ..plain
            },
            all(Lines::All),
        ),
    ];
    let only = std::env::var("VC1_ONLY").unwrap_or_default();
    for (name, set, wants) in sets {
        if !only.is_empty() && !only.split(',').any(|only| only == name) {
            continue;
        }
        for seed in 1..=seeds {
            let mut lot = Lot::new(set, seed);
            let frames: Vec<_> = wants.iter().map(|want| lot.frame(*want)).collect();
            let (data, end) = if set.advanced {
                let mut data = set.units();
                frames.iter().for_each(|frame| data.extend(frame));
                (data, "vc1")
            } else {
                let mut data = vec![frames.len() as u8, 0, 0, 0xC5, 4, 0, 0, 0];
                data.extend(set.bytes(true));
                data.extend(set.size[1].to_le_bytes());
                data.extend(set.size[0].to_le_bytes());
                data.extend(12u32.to_le_bytes());
                data.extend([0; 8]);
                data.extend(25u32.to_le_bytes());
                for (i, frame) in frames.iter().enumerate() {
                    data.extend(
                        (frame.len() as u32 | if i == 0 { 1 << 31 } else { 0 }).to_le_bytes(),
                    );
                    data.extend((i as u32 * 40).to_le_bytes());
                    data.extend(frame);
                }
                (data, "rcv")
            };
            std::fs::write(format!("{folder}/{name}-{seed}.{end}"), data).expect("room for it");
        }
    }
}
