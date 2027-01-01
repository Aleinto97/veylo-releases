//! Cuts the typefaces of the app out of the variable ones they come from.
//!
//! Veylo does not set the weight of a variable typeface, and the whole ones are ten times as large as what the app
//! writes with them. What is kept: Latin with all its accents (also of the names and the subtitles of films),
//! punctuation, and the arrows and signs the interface uses.

mod layout;
mod sfnt;
mod vary;

use std::collections::{BTreeMap, BTreeSet};

use veylo_base::ensure;
use veylo_base::error::{Context, Result};

use self::layout::{Layout, Numbers};
use self::sfnt::{Out, Table, Tables};
use self::vary::{round, Changes, Moves};
use crate::{root, Words};

pub const HOW: &str = "<Inter.ttf> <Outfit.ttf> [<folder>]   the app's typefaces (apps/veylo/assets) out of
    ofl/inter/Inter[opsz,wght].ttf and ofl/outfit/Outfit[wght].ttf of https://github.com/google/fonts
    (Inter 4.001, Outfit 1.100; both under the Open Font License, see licenses/)";

/// Besides Latin.
const SIGNS: [char; 32] = [
    '\u{2bb}', '\u{2bc}', '\u{2c6}', '\u{2da}', '\u{2dc}', '\u{300}', '\u{301}', '\u{303}',
    '\u{304}', '\u{308}', '\u{309}', '\u{323}', '\u{2002}', '\u{2009}', '\u{200b}', '\u{2013}',
    '\u{2014}', '\u{2018}', '\u{2019}', '\u{201a}', '\u{201c}', '\u{201d}', '\u{201e}', '\u{2022}',
    '\u{2026}', '\u{2032}', '\u{2033}', '\u{2039}', '\u{203a}', '\u{2044}', '\u{2074}', '\u{20ac}',
];
const MORE_SIGNS: [char; 6] = [
    '\u{2122}', '\u{2191}', '\u{2193}', '\u{2212}', '\u{2215}', '\u{feff}',
];
fn letters() -> impl Iterator<Item = char> {
    (' '..'\u{250}')
        .chain('\u{1e00}'..'\u{1f00}')
        .chain(SIGNS)
        .chain(MORE_SIGNS)
}
/// How letters stand for each other and beside each other that the app asks for.
const STANDS_FOR: [&[u8; 4]; 2] = [b"ccmp", b"locl"];
const STANDS_BESIDE: [&[u8; 4]; 3] = [b"kern", b"mark", b"mkmk"];

/// The glyph of each letter a typeface has.
fn by_letter(cmap: &[u8]) -> Result<BTreeMap<u32, u16>> {
    let cmap = Table(cmap);
    let mut all = BTreeMap::new();
    for i in 0..usize::from(cmap.u16(2)?) {
        let table = cmap.at(cmap.u32(8 + 8 * i)?)?;
        match table.u16(0)? {
            4 => {
                let many = usize::from(table.u16(6)?) / 2;
                for i in 0..many {
                    let (last, first) = (table.u16(14 + 2 * i)?, table.u16(16 + 2 * (many + i))?);
                    let (more, at) = (table.u16(16 + 2 * (2 * many + i))?, 16 + 2 * (3 * many + i));
                    let offset = usize::from(table.u16(at)?);
                    for letter in first..=last {
                        let glyph = match offset {
                            0 => letter.wrapping_add(more),
                            _ => match table.u16(at + offset + 2 * usize::from(letter - first))? {
                                0 => 0,
                                glyph => glyph.wrapping_add(more),
                            },
                        };
                        if glyph != 0 && letter != 0xffff {
                            all.entry(letter.into()).or_insert(glyph);
                        }
                    }
                }
            }
            12 => {
                for i in 0..table.u32(12)? {
                    let at = 16 + 12 * i;
                    let (first, last, glyph) =
                        (table.u32(at)?, table.u32(at + 4)?, table.u32(at + 8)?);
                    all.extend(
                        (first..=last)
                            .map(|letter| (letter as u32, (glyph + letter - first) as u16)),
                    );
                }
            }
            _ => {}
        }
    }
    Ok(all)
}
/// The same written again: runs of letters whose glyphs follow each other, and where those are short, several runs with
/// each letter's glyph behind them.
fn write_letters(letters: &BTreeMap<u16, u16>) -> Vec<u8> {
    // (A run takes eight bytes; a letter that is told by itself two.)
    let mut runs: Vec<(u16, Vec<u16>, bool)> = Vec::new();
    for (letter, glyph) in letters {
        match runs.last_mut() {
            Some((first, all, _))
                if usize::from(letter - *first) == all.len()
                    && *glyph == all[all.len() - 1] + 1 =>
            {
                all.push(*glyph);
            }
            _ => runs.push((*letter, vec![*glyph], true)),
        }
    }
    let mut all: Vec<(u16, Vec<u16>, bool)> = Vec::new();
    for (first, glyphs, _) in runs {
        match all.last_mut() {
            Some((before, others, follows))
                if usize::from(first - *before) == others.len()
                    && glyphs.len() < 5
                    && (!*follows || others.len() < 5) =>
            {
                others.extend(glyphs);
                *follows = false;
            }
            _ => all.push((first, glyphs, true)),
        }
    }
    all.push((0xffff, vec![0], true));
    let (mut firsts, mut lasts, mut by, mut offsets, mut told) = (
        Out::default(),
        Out::default(),
        Out::default(),
        Out::default(),
        Out::default(),
    );
    let many = all.len();
    for (i, (first, glyphs, follows)) in all.iter().enumerate() {
        firsts.u16(*first);
        lasts.u16(first + (glyphs.len() - 1) as u16);
        if *follows {
            by.u16(glyphs[0].wrapping_sub(*first));
            offsets.u16(0);
        } else {
            by.u16(0);
            // (From here to there.)
            offsets.u16((2 * (many - i) + told.0.len()) as u16);
            glyphs.iter().for_each(|glyph| told.u16(*glyph));
        }
    }
    let log = many.ilog2() as u16;
    let mut table = Out::default();
    let twice = 2 * many as u16;
    for v in [
        4,
        (16 + 8 * many + told.0.len()) as u16,
        0,
        twice,
        2 << log,
        log,
        twice - (2 << log),
    ] {
        table.u16(v);
    }
    for part in [lasts, Out(vec![0; 2]), firsts, by, offsets, told] {
        table.0.extend(part.0);
    }
    // (One table, for Unicode and for Windows.)
    let mut cmap = Out::default();
    for v in [0, 2, 0, 3, 0, 20, 3, 1, 0, 20] {
        cmap.u16(v);
    }
    cmap.0.extend(table.0);
    cmap.0
}

/// A glyph: lines around, each of points that lie on it or beside it; or other glyphs, each somewhere.
#[derive(Clone)]
enum Glyph {
    Lines {
        points: Vec<[f64; 2]>,
        on: Vec<bool>,
        ends: Vec<usize>,
    },
    /// (How each is turned stays as it is written.)
    Parts(Vec<Piece>),
}
#[derive(Clone)]
struct Piece {
    glyph: u16,
    at: [f64; 2],
    flags: u16,
    turned: Vec<u8>,
}
impl Glyph {
    fn read(data: &[u8]) -> Result<Self> {
        if data.is_empty() {
            return Ok(Self::Lines {
                points: Vec::new(),
                on: Vec::new(),
                ends: Vec::new(),
            });
        }
        let table = Table(data);
        let many = table.i16(0)?;
        if many < 0 {
            let (mut at, mut parts) = (10, Vec::new());
            loop {
                let (flags, glyph) = (table.u16(at)?, table.u16(at + 2)?);
                ensure!(flags & 0x2 != 0, "a part that is set on a point");
                let (x, y) = match flags & 1 {
                    1 => (table.i16(at + 4)?, table.i16(at + 6)?),
                    _ => (
                        i16::from(table.u8(at + 4)? as i8),
                        i16::from(table.u8(at + 5)? as i8),
                    ),
                };
                at += if flags & 1 == 1 { 8 } else { 6 };
                let long = [(0x8, 2), (0x40, 4), (0x80, 8)]
                    .iter()
                    .find(|(flag, _)| flags & flag != 0);
                let long = long.map_or(0, |(_, long)| *long);
                let turned = data
                    .get(at..at + long)
                    .context("a part that is cut off")?
                    .to_vec();
                at += long;
                parts.push(Piece {
                    glyph,
                    at: [f64::from(x), f64::from(y)],
                    flags,
                    turned,
                });
                if flags & 0x20 == 0 {
                    return Ok(Self::Parts(parts));
                }
            }
        }
        let ends = table.numbers(10, many as usize)?;
        let all = ends.last().map_or(0, |last| usize::from(*last) + 1);
        let mut at = 10 + 2 * ends.len();
        at += 2 + usize::from(table.u16(at)?);
        let mut flags = Vec::new();
        while flags.len() < all {
            let flag = table.u8(at)?;
            at += 1;
            flags.push(flag);
            if flag & 8 != 0 {
                flags.extend(vec![flag; table.u8(at)?.into()]);
                at += 1;
            }
        }
        let mut points = vec![[0.; 2]; all];
        for (way, (short, same)) in [(2, 16), (4, 32)].into_iter().enumerate() {
            let mut v = 0_i32;
            for (point, flag) in points.iter_mut().zip(&flags) {
                match (flag & short != 0, flag & same != 0) {
                    (true, plus) => {
                        let by = i32::from(table.u8(at)?);
                        v += if plus { by } else { -by };
                        at += 1;
                    }
                    (false, true) => {}
                    (false, false) => {
                        v += i32::from(table.i16(at)?);
                        at += 2;
                    }
                }
                point[way] = v.into();
            }
        }
        let on = flags.iter().map(|flag| flag & 1 == 1).collect();
        Ok(Self::Lines {
            points,
            on,
            ends: ends.into_iter().map(usize::from).collect(),
        })
    }
    fn write(&self, around: [i16; 4], numbers: &Numbers) -> Result<Vec<u8>> {
        let mut out = Out::default();
        let (points, on, ends) = match self {
            Self::Lines { points, .. } if points.is_empty() => return Ok(Vec::new()),
            Self::Lines { points, on, ends } => (points, on, ends),
            Self::Parts(parts) => {
                out.i16(-1);
                around.iter().for_each(|v| out.i16(*v));
                for (i, part) in parts.iter().enumerate() {
                    let at = part.at.map(round);
                    let is_short = at.iter().all(|v| i8::try_from(*v).is_ok());
                    // (Whether its offsets take two bytes, whether another one follows, and that it has no program.)
                    let mut flags = part.flags & !0x121 | u16::from(!is_short);
                    flags |= if i + 1 < parts.len() { 0x20 } else { 0 };
                    out.u16(flags);
                    out.u16(
                        *numbers
                            .get(&part.glyph)
                            .context("a part that is not kept")?,
                    );
                    for v in at {
                        match is_short {
                            true => out.0.push(v as i8 as u8),
                            false => out.i16(v),
                        }
                    }
                    out.0.extend(&part.turned);
                }
                return Ok(out.0);
            }
        };
        out.i16(ends.len() as i16);
        around.iter().for_each(|v| out.i16(*v));
        ends.iter().for_each(|end| out.u16(*end as u16));
        out.u16(0);
        let (mut flags, mut ways) = (Vec::new(), [Vec::new(), Vec::new()]);
        let mut last = [0_i16; 2];
        for (i, (point, on)) in points.iter().zip(on).enumerate() {
            // (The first one says that lines may lie over each other.)
            let mut flag = u8::from(*on) | if i == 0 { 0x40 } else { 0 };
            for (way, (short, same)) in [(2, 16), (4, 32)].into_iter().enumerate() {
                let v = round(point[way]);
                let by = v - std::mem::replace(&mut last[way], v);
                match by {
                    0 => flag |= same,
                    -255..=255 => {
                        flag |= short | if by > 0 { same } else { 0 };
                        ways[way].push(by.unsigned_abs() as u8);
                    }
                    _ => ways[way].extend(by.to_be_bytes()),
                }
            }
            flags.push(flag);
        }
        for same in flags.chunk_by(|one, other| one == other) {
            for some in same.chunks(256) {
                match some.len() {
                    1 => out.0.push(some[0]),
                    long => out.0.extend([some[0] | 8, (long - 1) as u8]),
                }
            }
        }
        out.0.extend(ways.concat());
        Ok(out.0)
    }
}

/// All glyphs of a typeface at a place of its axes: what each is, how wide, and how far its left edge is from where it
/// begins.
struct Glyphs {
    all: BTreeMap<u16, Glyph>,
    wide: BTreeMap<u16, i16>,
}
fn glyph_data(tables: &Tables, glyph: u16) -> Result<&[u8]> {
    let (loca, glyf) = (
        Table(tables.get(b"loca").context("no loca")?),
        tables.get(b"glyf").context("no glyf")?,
    );
    let is_long = Table(&tables[b"head"]).u16(50)? != 0;
    let at = |glyph: usize| match is_long {
        true => loca.u32(4 * glyph),
        false => loca.u16(2 * glyph).map(|at| 2 * usize::from(at)),
    };
    let glyph = usize::from(glyph);
    glyf.get(at(glyph)?..at(glyph + 1)?)
        .context("a glyph that is cut off")
}
/// How wide a glyph is by itself, and where its left edge is.
fn measures(tables: &Tables, glyph: u16) -> Result<(u16, i16)> {
    let (hmtx, many) = (
        Table(&tables[b"hmtx"]),
        usize::from(Table(&tables[b"hhea"]).u16(34)?),
    );
    let glyph = usize::from(glyph);
    if glyph < many {
        return Ok((hmtx.u16(4 * glyph)?, hmtx.i16(4 * glyph + 2)?));
    }
    Ok((
        hmtx.u16(4 * many - 4)?,
        hmtx.i16(4 * many + 2 * (glyph - many))?,
    ))
}
impl Glyphs {
    fn moved(tables: &Tables, kept: &BTreeSet<u16>, moves: &Moves<'_>) -> Result<Self> {
        let mut all = Self {
            all: BTreeMap::new(),
            wide: BTreeMap::new(),
        };
        for glyph in kept {
            let data = glyph_data(tables, *glyph)?;
            let mut one = Glyph::read(data)?;
            let (wide, left) = measures(tables, *glyph)?;
            let edge = if data.is_empty() {
                0
            } else {
                Table(data).i16(2)?
            };
            // Behind its own points four more: where it begins and ends, and the same from above to below.
            let begins = f64::from(edge - left);
            let more = [
                [begins, 0.],
                [begins + f64::from(wide), 0.],
                [0., 0.],
                [0., 0.],
            ];
            let (mut points, ends) = match &one {
                Glyph::Lines { points, ends, .. } => (points.clone(), ends.clone()),
                Glyph::Parts(parts) => (parts.iter().map(|part| part.at).collect(), Vec::new()),
            };
            let own = points.len();
            points.extend(more);
            // (Each of those, and each part of a glyph, goes by itself.)
            let ends: Vec<usize> = ends
                .into_iter()
                .chain(if let Glyph::Lines { .. } = one {
                    own..own + 4
                } else {
                    0..own + 4
                })
                .collect();
            let by = moves.of(*glyph, &points, &ends)?;
            for (point, by) in points.iter_mut().zip(by) {
                (0..2).for_each(|way| point[way] += by[way]);
            }
            all.wide
                .insert(*glyph, round(points[own + 1][0] - points[own][0]));
            let places = points[..own]
                .iter()
                .map(|point| point.map(|v| f64::from(round(v))));
            match &mut one {
                // (Where it begins is where it is drawn from: nothing else is kept of that.)
                Glyph::Lines { points, .. } => *points = places.collect(),
                Glyph::Parts(parts) => parts
                    .iter_mut()
                    .zip(places)
                    .for_each(|(part, at)| part.at = at),
            }
            // (What stands where a typeface has no letter is not drawn: another typeface has it.)
            if *glyph == 0 {
                one = Glyph::read(&[])?;
            }
            all.all.insert(*glyph, one);
        }
        Ok(all)
    }
    /// The points of a glyph with all its parts.
    fn points(&self, glyph: u16, deep: usize) -> Result<Vec<[f64; 2]>> {
        ensure!(deep < 8, "parts in parts in parts");
        match self.all.get(&glyph).context("a part that is not kept")? {
            Glyph::Lines { points, .. } => Ok(points.clone()),
            Glyph::Parts(parts) => {
                let mut all = Vec::new();
                for part in parts {
                    let turned = Table(&part.turned);
                    let [a, b, c, d] = match part.turned.len() {
                        0 => [1., 0., 0., 1.],
                        2 => [turned.f2dot14(0)?, 0., 0., turned.f2dot14(0)?],
                        4 => [turned.f2dot14(0)?, 0., 0., turned.f2dot14(2)?],
                        _ => [
                            turned.f2dot14(0)?,
                            turned.f2dot14(2)?,
                            turned.f2dot14(4)?,
                            turned.f2dot14(6)?,
                        ],
                    };
                    let points = self.points(part.glyph, deep + 1)?.into_iter();
                    all.extend(
                        points
                            .map(|[x, y]| [a * x + c * y + part.at[0], b * x + d * y + part.at[1]]),
                    );
                }
                Ok(all)
            }
        }
    }
    /// What lies around it: its left, lower, right and upper edge.
    fn around(&self, glyph: u16) -> Result<[i16; 4]> {
        let points = self.points(glyph, 0)?;
        let edge = |way: usize, least: fn(f64, f64) -> f64| {
            points
                .iter()
                .map(|point| point[way])
                .reduce(least)
                .unwrap_or(0.)
        };
        let (min, max): (fn(f64, f64) -> f64, _) = (f64::min, f64::max as fn(f64, f64) -> f64);
        Ok([
            edge(0, min).floor() as i16,
            edge(1, min).floor() as i16,
            edge(0, max).ceil() as i16,
            edge(1, max).ceil() as i16,
        ])
    }
}

/// A typeface of these letters alone, at this place of its axes.
pub fn cut(file: &[u8], axes: &[(&str, f64)]) -> Result<Vec<u8>> {
    let tables = sfnt::read(file)?;
    let table = |name: &[u8; 4]| {
        tables
            .get(name)
            .map(Vec::as_slice)
            .with_context(|| String::from_utf8_lossy(name).into_owned())
    };
    let place = vary::place(&tables, axes)?;
    let gdef = table(b"GDEF")?;
    let changes = Changes::read(Table(gdef).at(Table(gdef).u32(14)?)?, &place)?;
    let stands_for = Layout::read(table(b"GSUB")?, false, &STANDS_FOR, &changes)?;
    let stands_beside = Layout::read(table(b"GPOS")?, true, &STANDS_BESIDE, &changes)?;

    let known = by_letter(table(b"cmap")?)?;
    let written: BTreeMap<u16, u16> = letters()
        .filter_map(|letter| Some((letter as u16, *known.get(&u32::from(letter))?)))
        .collect();
    let mut kept: BTreeSet<u16> = written.values().copied().chain([0]).collect();
    stands_for.close(&mut kept);
    let mut todo: Vec<u16> = kept.iter().copied().collect();
    while let Some(glyph) = todo.pop() {
        if let Glyph::Parts(parts) = Glyph::read(glyph_data(&tables, glyph)?)? {
            todo.extend(
                parts
                    .iter()
                    .map(|part| part.glyph)
                    .filter(|glyph| kept.insert(*glyph)),
            );
        }
    }
    let numbers: Numbers = kept
        .iter()
        .enumerate()
        .map(|(new, old)| (*old, new as u16))
        .collect();
    let glyphs = Glyphs::moved(&tables, &kept, &Moves::new(&tables, &place)?)?;

    let (mut glyf, mut loca, mut hmtx) = (Vec::new(), Out::default(), Out::default());
    let (mut whole, mut widest) = ([i16::MAX, i16::MAX, i16::MIN, i16::MIN], 0);
    for glyph in &kept {
        loca.u16((glyf.len() / 2) as u16);
        let around = glyphs.around(*glyph)?;
        let data = glyphs.all[glyph].write(around, &numbers)?;
        if !data.is_empty() {
            (0..2).for_each(|i| whole[i] = whole[i].min(around[i]));
            (2..4).for_each(|i| whole[i] = whole[i].max(around[i]));
        }
        glyf.extend(data);
        glyf.resize(glyf.len().next_multiple_of(2), 0);
        let wide = glyphs.wide[glyph].max(0) as u16;
        widest = widest.max(wide);
        hmtx.u16(wide);
        hmtx.i16(around[0]);
    }
    ensure!(
        glyf.len() < 1 << 17,
        "more glyphs than two bytes can tell of"
    );
    loca.u16((glyf.len() / 2) as u16);

    let many = kept.len() as u16;
    let mut out = Tables::new();
    let mut put = |name: &[u8; 4], data: Vec<u8>| drop(out.insert(*name, data));
    let change = |name: &[u8; 4], with: &[(usize, u16)]| -> Result<Vec<u8>> {
        let mut data = table(name)?.to_vec();
        for (at, v) in with {
            data.get_mut(*at..at + 2)
                .context("a table that is cut off")?
                .copy_from_slice(&v.to_be_bytes());
        }
        Ok(data)
    };
    let edges = [36, 38, 40, 42].into_iter().zip(whole.map(|v| v as u16));
    // (Offsets to glyphs of two bytes.)
    put(
        b"head",
        change(b"head", &edges.chain([(50, 0)]).collect::<Vec<_>>())?,
    );
    put(b"hhea", change(b"hhea", &[(10, widest), (34, many)])?);
    put(b"maxp", change(b"maxp", &[(4, many)])?);
    let weight = axes
        .iter()
        .find(|(name, _)| *name == "wght")
        .map_or(400, |(_, weight)| *weight as u16);
    let (first, last) = (
        written.keys().next().copied().unwrap_or(0),
        written.keys().next_back().copied().unwrap_or(0),
    );
    put(
        b"OS/2",
        change(b"OS/2", &[(4, weight), (64, first), (66, last)])?,
    );
    put(b"name", names(table(b"name")?)?);
    // (Without names of glyphs.)
    let mut post = table(b"post")?.get(..32).context("post")?.to_vec();
    post[..4].copy_from_slice(&0x0003_0000_u32.to_be_bytes());
    put(b"post", post);
    put(
        b"cmap",
        write_letters(
            &written
                .iter()
                .map(|(letter, glyph)| (*letter, numbers[glyph]))
                .collect(),
        ),
    );
    put(b"glyf", glyf);
    put(b"loca", loca.0);
    put(b"hmtx", hmtx.0);
    let mut sets = Vec::new();
    put(b"GSUB", stands_for.write(&numbers, &mut sets)?);
    put(b"GPOS", stands_beside.write(&numbers, &mut sets)?);
    put(b"GDEF", layout::kinds(gdef, &numbers, &sets)?);
    Ok(sfnt::write(out))
}
/// What a typeface is called, whose it is and on what terms (the first names): all else is of its axes.
fn names(name: &[u8]) -> Result<Vec<u8>> {
    let table = Table(name);
    let texts = usize::from(table.u16(4)?);
    let mut kept = Vec::new();
    for i in 0..usize::from(table.u16(2)?) {
        let row = table.numbers(6 + 12 * i, 6)?;
        // (For Windows, in English, which every system reads.)
        if row[0] == 3 && row[2] == 0x409 && row[3] < 25 {
            let from = texts + usize::from(row[5]);
            kept.push((
                row.clone(),
                name.get(from..from + usize::from(row[4]))
                    .context("a name that is cut off")?,
            ));
        }
    }
    let (mut out, mut text) = (Out::default(), Vec::<u8>::new());
    out.u16(0);
    out.count(&kept);
    out.u16(6 + 12 * kept.len() as u16);
    for (row, one) in kept {
        row[..5].iter().for_each(|v| out.u16(*v));
        out.u16(text.len() as u16);
        text.extend(one);
    }
    out.0.extend(text);
    Ok(out.0)
}

pub fn run(with: &[String]) -> Result<()> {
    let mut words = Words::new(with);
    let (inter, outfit) = (std::fs::read(words.path()?)?, std::fs::read(words.path()?)?);
    let folder = words
        .rest()
        .pop()
        .map_or(root()?.join("apps/veylo/assets"), Into::into);
    for (name, file, axes) in [
        (
            "Inter-Medium.ttf",
            &inter,
            &[("wght", 500.), ("opsz", 14.)][..],
        ),
        (
            "Inter-SemiBold.ttf",
            &inter,
            &[("wght", 600.), ("opsz", 14.)],
        ),
        ("Outfit-Bold.ttf", &outfit, &[("wght", 700.)]),
        ("Outfit-ExtraBold.ttf", &outfit, &[("wght", 800.)]),
    ] {
        let cut = cut(file, axes).with_context(|| name.to_owned())?;
        std::fs::write(folder.join(name), &cut)?;
        println!(
            "{name}: {} letters, {} bytes",
            by_letter(&sfnt::read(&cut)?[b"cmap"])?.len(),
            cut.len()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_come_back() {
        let letters = BTreeMap::from([
            (65, 3),
            (66, 4),
            (67, 9),
            (68, 20),
            (69, 7),
            (70, 8),
            (71, 9),
            (72, 10),
            (73, 11),
            (74, 2),
            (80, 5),
            (0xfeff, 1),
        ]);
        let back = by_letter(&write_letters(&letters)).unwrap();
        assert_eq!(
            back,
            letters
                .iter()
                .map(|(letter, glyph)| (u32::from(*letter), *glyph))
                .collect()
        );
    }
    #[test]
    fn a_glyph_comes_back() {
        let lines = Glyph::Lines {
            points: vec![
                [0., 0.],
                [300., 0.],
                [300., -5.],
                [300., 10.],
                [0., 10.],
                [0., 0.],
                [5., 5.],
            ],
            on: vec![true, true, true, true, true, false, false],
            ends: vec![4, 6],
        };
        let numbers = Numbers::from([(7, 2)]);
        let written = lines.write([0, -5, 300, 10], &numbers).unwrap();
        let (
            Glyph::Lines { points, on, ends },
            Glyph::Lines {
                points: a,
                on: b,
                ends: c,
            },
        ) = (Glyph::read(&written).unwrap(), lines)
        else {
            panic!()
        };
        assert_eq!((points, on, ends), (a, b, c));
        let parts = Glyph::Parts(vec![
            Piece {
                glyph: 7,
                at: [0., 5.],
                flags: 0x2,
                turned: Vec::new(),
            },
            Piece {
                glyph: 7,
                at: [500., 5.],
                flags: 0xa,
                turned: vec![0x20, 0],
            },
        ]);
        let Glyph::Parts(back) = Glyph::read(&parts.write([0; 4], &numbers).unwrap()).unwrap()
        else {
            panic!()
        };
        let back: Vec<_> = back
            .iter()
            .map(|part| (part.glyph, part.at, part.turned.len()))
            .collect();
        assert_eq!(back, [(2, [0., 5.], 0), (2, [500., 5.], 2)]);
        assert!(Glyph::read(&written[..20]).is_err());
    }
    #[test]
    fn letters_are_chosen_once() {
        let mut all: Vec<char> = letters().collect();
        let many = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!((all.len(), many), (many, 560 + 256 + 38));
    }
}
