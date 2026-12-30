//! JPEG (ITU T.81 and what JFIF and Adobe add to it): eight bits a sample, line after line or in passes.
//!
//! A picture that comes line after line is handed on as it comes: nothing but the lines at work is kept.

mod bits;
mod blocks;
mod lines;
mod write;

use super::{Rows, MOST_BYTES, MOST_SIDE};
use crate::swdec::cosine::Block;
use bits::{Bits, Codes, Said};
use blocks::{put, read_block, read_first, read_more, read_whole};
use lines::Lines;
pub(super) use write::write;

/// What the file says before its samples.
struct Frame {
    wide: usize,
    high: usize,
    parts: Vec<Part>,
    in_passes: bool,
    /// The most samples of a part across and down in the least square that has some of all of them.
    most: [usize; 2],
    colors: Colors,
}
/// Light, or one of the two colours, or red, green, blue, or an ink.
struct Part {
    id: u8,
    /// How many blocks of it lie across and down in the least square of all.
    share: [usize; 2],
    /// Which table its coefficients are multiplied by.
    table: usize,
    /// Its blocks across, with those that fill the last square.
    blocks: usize,
    /// All of its coefficients, where they come in several passes.
    kept: Vec<[i16; 64]>,
    /// The lines at work, after the last one of the square above.
    lines: Vec<u8>,
    before: i32,
}
#[derive(Clone, Copy, PartialEq)]
enum Colors {
    Grey,
    /// Light and two colours.
    Ycc,
    Rgb,
    /// Four inks, and how much of the paper they leave (Adobe), or how much of it they cover.
    Cmyk {
        leave: bool,
    },
    /// The first three of these as light and colours.
    Ycck,
}

/// Which table of codes a part uses in a pass: for the first coefficient, and for the others.
struct Turn {
    part: usize,
    codes: [usize; 2],
}
/// A pass: from which coefficient to which, and which bits of them.
#[derive(Clone, Copy)]
struct Pass {
    from: usize,
    to: usize,
    /// The bit that was there before (nothing: this is the first of them), and the one it goes down to.
    high: u32,
    low: u32,
}

#[derive(Default)]
struct Tables {
    /// By the place in a [`Block`].
    steps: [Option<Box<[u16; 64]>>; 4],
    codes: [[Option<Box<Codes>>; 4]; 2],
    restart: usize,
    /// What Adobe says of the colours, and whether JFIF says something.
    adobe: Option<u8>,
    is_jfif: bool,
}

pub(super) fn is_one(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xff, 0xd8, 0xff])
}
/// Reads it, and gives its lines to what `begin` makes of its size.
pub(super) fn read<R: Rows>(
    bytes: &[u8],
    begin: impl FnOnce([usize; 2]) -> Option<R>,
) -> Option<R> {
    let (mut tables, mut frame, mut begin) = (Tables::default(), None::<Frame>, Some(begin));
    let mut rest = bytes.get(2..)?;
    let (mut out, mut said) = (None, Said::default());
    // (What is there of a file that breaks off is shown.)
    while let Some((marker, body, after)) = segment(rest) {
        rest = after;
        match marker {
            0xd9 => break,
            0xdb => tables.read_steps(body)?,
            0xc4 => tables.read_codes(body)?,
            0xdd => tables.restart = usize::from(word(body, 0)?),
            0xe0 if body.starts_with(b"JFIF\0") => tables.is_jfif = true,
            0xee if body.starts_with(b"Adobe") => tables.adobe = body.get(11).copied(),
            0xc0..=0xc2 if frame.is_none() => frame = Some(Frame::read(body, marker == 0xc2)?),
            // (Others have more bits, lose nothing, or are written in another way: nobody shows those.)
            0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf | 0xc0..=0xc2 => return None,
            0xda => {
                let frame = frame.as_mut()?;
                let (turns, pass) = frame.read_pass(body)?;
                let size = [frame.wide, frame.high];
                if let Some(begin) = begin.take() {
                    frame.colors = tables.colors(frame);
                    let is_all = turns.len() == frame.parts.len();
                    // (Every block takes a bit at the least.)
                    if frame.blocks() / 8 > bytes.len() {
                        return None;
                    }
                    if frame.in_passes || !is_all {
                        frame.keep_all()?;
                    }
                    out = Some(begin(size)?);
                }
                rest = said.read(rest);
                let mut bits = said.bits();
                match frame.is_kept() {
                    true => frame.pass(&tables, &turns, pass, &mut bits)?,
                    false => frame.straight(&tables, &turns, &mut bits, out.as_mut()?)?,
                }
                if !frame.is_kept() {
                    break;
                }
            }
            _ => {}
        }
    }
    let frame = frame.as_mut()?;
    if frame.is_kept() {
        frame.finish(&tables, out.as_mut()?)?;
    }
    out
}
/// The next marker, what it says, and what comes after that.
fn segment(mut rest: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    loop {
        let at = rest.iter().position(|b| *b == 0xff)?;
        rest = &rest[at + 1..];
        match *rest.first()? {
            // (Fill, a sample like a marker, and what has no length.)
            0 | 0xff | 0x01 | 0xd0..=0xd8 => {}
            0xd9 => return Some((0xd9, &[], &rest[1..])),
            marker => {
                let length = usize::from(word(rest, 1)?);
                let (whole, after) = rest[1..].split_at_checked(length)?;
                return Some((marker, whole.get(2..)?, after));
            }
        }
    }
}
fn word(bytes: &[u8], at: usize) -> Option<u16> {
    let bytes = bytes.get(at..at + 2)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

/// Where the coefficients lie in a [`Block`], in the order in which they come. (A run that goes past the last one
/// ends there.)
const PLACES: [u8; 80] = {
    let (mut places, mut i, mut line) = ([63; 80], 0, 0);
    while line < 15 {
        let mut step = 0;
        while step <= line {
            // Up and to the right on the even ones, down on the others.
            let (across, down) = match line % 2 {
                0 => (step, line - step),
                _ => (line - step, step),
            };
            if across < 8 && down < 8 {
                places[i] = (across * 8 + down) as u8;
                i += 1;
            }
            step += 1;
        }
        line += 1;
    }
    places
};

impl Tables {
    fn read_steps(&mut self, mut body: &[u8]) -> Option<()> {
        while let Some((first, rest)) = body.split_first() {
            let (wide, which) = (first >> 4 != 0, usize::from(first & 15));
            let (all, rest) = rest.split_at_checked(if wide { 128 } else { 64 })?;
            let mut steps = Box::new([0; 64]);
            for i in 0..64 {
                steps[usize::from(PLACES[i])] = match wide {
                    true => word(all, 2 * i)?,
                    false => u16::from(all[i]),
                };
            }
            *self.steps.get_mut(which)? = Some(steps);
            body = rest;
        }
        Some(())
    }
    fn read_codes(&mut self, mut body: &[u8]) -> Option<()> {
        while let Some((first, rest)) = body.split_first() {
            let (kind, which) = (usize::from(first >> 4), usize::from(first & 15));
            let (many, rest) = rest.split_first_chunk::<16>()?;
            let count = many.iter().map(|n| usize::from(*n)).sum::<usize>();
            let (values, rest) = rest.split_at_checked(count).filter(|_| count <= 256)?;
            let codes = Codes::new(many, values, kind == 1)?;
            *self.codes.get_mut(kind)?.get_mut(which)? = Some(Box::new(codes));
            body = rest;
        }
        Some(())
    }
    fn colors(&self, frame: &Frame) -> Colors {
        let ids: Vec<u8> = frame.parts.iter().map(|part| part.id).collect();
        match (frame.parts.len(), self.adobe) {
            (1, _) => Colors::Grey,
            (3, Some(0)) if !self.is_jfif => Colors::Rgb,
            (3, None) if !self.is_jfif && ids == *b"RGB" => Colors::Rgb,
            (3, _) => Colors::Ycc,
            (_, Some(2)) => Colors::Ycck,
            (_, adobe) => Colors::Cmyk {
                leave: adobe.is_some(),
            },
        }
    }
    fn steps(&self, part: &Part) -> Option<&[u16; 64]> {
        self.steps[part.table].as_deref()
    }
}

impl Frame {
    fn read(body: &[u8], in_passes: bool) -> Option<Self> {
        let [bits, _, _, _, _, count] = *body.first_chunk::<6>()?;
        let (high, wide) = (usize::from(word(body, 1)?), usize::from(word(body, 3)?));
        let is_fine = bits == 8 && wide.min(high) > 0 && wide.max(high) <= MOST_SIDE;
        if !is_fine || !matches!(count, 1 | 3 | 4) {
            return None;
        }
        let mut parts = Vec::new();
        for part in body.get(6..6 + 3 * usize::from(count))?.chunks_exact(3) {
            let share = [part[1] >> 4, part[1] & 15].map(usize::from);
            if share.iter().any(|n| !(1..=4).contains(n)) || part[2] > 3 {
                return None;
            }
            parts.push(Part {
                id: part[0],
                share,
                table: usize::from(part[2]),
                blocks: 0,
                kept: Vec::new(),
                lines: Vec::new(),
                before: 0,
            });
        }
        if let [one] = &mut parts[..] {
            // (Alone, it has nobody to share with.)
            one.share = [1, 1];
        }
        let most = [0, 1].map(|i| parts.iter().map(|part| part.share[i]).max().unwrap_or(1));
        let mut frame = Self {
            wide,
            high,
            parts,
            in_passes,
            most,
            colors: Colors::Grey,
        };
        let [squares, _] = frame.squares();
        for part in &mut frame.parts {
            part.blocks = squares * part.share[0];
        }
        Some(frame)
    }
    /// The least squares that have some of every part, across and down.
    fn squares(&self) -> [usize; 2] {
        let size = [self.wide, self.high];
        [0, 1].map(|i| size[i].div_ceil(8 * self.most[i]))
    }
    /// The samples of a part across and down that belong to the picture.
    fn size_of(&self, part: &Part) -> [usize; 2] {
        [
            (self.wide * part.share[0]).div_ceil(self.most[0]),
            (self.high * part.share[1]).div_ceil(self.most[1]),
        ]
    }
    fn read_pass(&self, body: &[u8]) -> Option<(Vec<Turn>, Pass)> {
        let (count, body) = body.split_first()?;
        let (parts, last) = body.split_at_checked(2 * usize::from(*count))?;
        let mut turns = Vec::new();
        for said in parts.chunks_exact(2) {
            let part = self.parts.iter().position(|part| part.id == said[0])?;
            let codes = [said[1] >> 4, said[1] & 15].map(usize::from);
            let is_fine = codes.iter().all(|codes| *codes < 4);
            if !is_fine || turns.iter().any(|turn: &Turn| turn.part == part) {
                return None;
            }
            turns.push(Turn { part, codes });
        }
        let [from, to, bits] = *last.first_chunk::<3>()?;
        let pass = match self.in_passes {
            false => Pass {
                from: 0,
                to: 63,
                high: 0,
                low: 0,
            },
            true => Pass {
                from: usize::from(from),
                to: usize::from(to),
                high: u32::from(bits >> 4),
                low: u32::from(bits & 15),
            },
        };
        let is_first = pass.from == 0 && (pass.to == 0 || !self.in_passes);
        let is_other = pass.from > 0 && pass.to >= pass.from && pass.to < 64 && turns.len() == 1;
        let is_fine =
            !turns.is_empty() && pass.low < 14 && pass.high < 15 && (is_first || is_other);
        is_fine.then_some((turns, pass))
    }
    fn is_kept(&self) -> bool {
        self.parts.iter().any(|part| !part.kept.is_empty())
    }
    /// How many there are in all of its parts together.
    fn blocks(&self) -> usize {
        let [across, down] = self.squares();
        let blocks = self.parts.iter().map(|part| part.share[0] * part.share[1]);
        across * down * blocks.sum::<usize>()
    }
    /// Room for all coefficients. `None`: that would be too much.
    fn keep_all(&mut self) -> Option<()> {
        if self.blocks() * 128 > MOST_BYTES {
            return None;
        }
        let [_, down] = self.squares();
        for part in &mut self.parts {
            part.kept = vec![[0; 64]; part.blocks * down * part.share[1]];
        }
        Some(())
    }

    /// The only pass, with all of the parts: each row of squares is shown as soon as it is there.
    fn straight(
        &mut self,
        tables: &Tables,
        turns: &[Turn],
        bits: &mut Bits,
        out: &mut impl Rows,
    ) -> Option<()> {
        let [across, down] = self.squares();
        let mut to_restart = tables.restart;
        let mut lines = Lines::new(self);
        let mut is_over = false;
        for part in &mut self.parts {
            // (The first one is the last of the row above.)
            part.lines = vec![0; part.blocks * 8 * (1 + 8 * part.share[1])];
        }
        let mut by = Vec::new();
        for turn in turns {
            let first = tables.codes[0][turn.codes[0]].as_deref()?;
            let others = tables.codes[1][turn.codes[1]].as_deref()?;
            by.push((
                turn.part,
                [first, others],
                tables.steps(&self.parts[turn.part])?,
            ));
        }
        let mut block = Block::default();
        for row in 0..down {
            for column in 0..across {
                if tables.restart > 0 && to_restart == 0 {
                    to_restart = tables.restart;
                    is_over = !bits.restart();
                    self.parts.iter_mut().for_each(|part| part.before = 0);
                }
                to_restart = to_restart.wrapping_sub(1);
                for (part, codes, steps) in &by {
                    let part = &mut self.parts[*part];
                    let stride = part.blocks * 8;
                    for y in 0..part.share[1] {
                        for x in 0..part.share[0] {
                            // (128 on top of every sample.)
                            block.all[0] = 1024;
                            if !is_over {
                                read_block(bits, *codes, steps, &mut part.before, &mut block);
                            }
                            let at = stride * (1 + 8 * y) + 8 * (column * part.share[0] + x);
                            block.make::<false>(&mut part.lines[at..], stride);
                        }
                    }
                }
                is_over |= bits.is_over();
            }
            lines.give(self, row, row + 1 == down, out);
        }
        Some(())
    }

    /// One of several passes, into what is kept.
    fn pass(&mut self, tables: &Tables, turns: &[Turn], pass: Pass, bits: &mut Bits) -> Option<()> {
        let mut squares = self.squares();
        let mut shares: Vec<[usize; 2]> = turns
            .iter()
            .map(|turn| self.parts[turn.part].share)
            .collect();
        if let [turn] = turns {
            // A part alone has only the blocks that belong to the picture.
            squares = self
                .size_of(&self.parts[turn.part])
                .map(|size| size.div_ceil(8));
            shares[0] = [1, 1];
        }
        self.parts.iter_mut().for_each(|part| part.before = 0);
        let (mut to_restart, mut empty) = (tables.restart, 0_u32);
        for row in 0..squares[1] {
            for column in 0..squares[0] {
                if tables.restart > 0 && to_restart == 0 {
                    to_restart = tables.restart;
                    empty = 0;
                    if !bits.restart() {
                        return Some(());
                    }
                    self.parts.iter_mut().for_each(|part| part.before = 0);
                }
                to_restart = to_restart.wrapping_sub(1);
                for (turn, [across, down]) in turns.iter().zip(&shares) {
                    let part = &mut self.parts[turn.part];
                    let first = || tables.codes[0][turn.codes[0]].as_deref();
                    let others = || tables.codes[1][turn.codes[1]].as_deref();
                    for y in 0..*down {
                        for x in 0..*across {
                            let at = (row * down + y) * part.blocks + column * across + x;
                            let block = part.kept.get_mut(at)?;
                            match (self.in_passes, pass.from, pass.high) {
                                (false, ..) => {
                                    read_whole(bits, [first()?, others()?], &mut part.before, block)
                                }
                                (_, 0, 0) => {
                                    bits.fill();
                                    let size = u32::from(bits.code(first()?)).min(15);
                                    part.before = part.before.wrapping_add(bits.number(size));
                                    block[0] = (part.before << pass.low) as i16;
                                }
                                (_, 0, _) => {
                                    bits.fill();
                                    block[0] |= (bits.take(1) << pass.low) as i16;
                                }
                                (_, _, 0) => read_first(bits, others()?, pass, &mut empty, block),
                                _ => read_more(bits, others()?, pass, &mut empty, block),
                            }
                        }
                    }
                }
                if bits.is_over() {
                    return Some(());
                }
            }
        }
        Some(())
    }
    /// Shows what all passes came to.
    fn finish(&mut self, tables: &Tables, out: &mut impl Rows) -> Option<()> {
        let [_, down] = self.squares();
        let mut lines = Lines::new(self);
        for row in 0..down {
            for part in &mut self.parts {
                let (stride, steps) = (part.blocks * 8, tables.steps(part)?);
                part.lines.resize(stride * (1 + 8 * part.share[1]), 0);
                for y in 0..part.share[1] {
                    let from = (row * part.share[1] + y) * part.blocks;
                    let blocks = &part.kept[from..from + part.blocks];
                    for (x, kept) in blocks.iter().enumerate() {
                        let mut block = Block::default();
                        for (i, (value, step)) in kept.iter().zip(steps).enumerate() {
                            if *value != 0 {
                                put(&mut block, i, i32::from(*value) * i32::from(*step));
                            }
                        }
                        block.all[0] = block.all[0].saturating_add(1024);
                        let at = stride * (1 + 8 * y) + 8 * x;
                        block.make::<false>(&mut part.lines[at..], stride);
                    }
                }
            }
            lines.give(self, row, row + 1 == down, out);
        }
        Some(())
    }
}
