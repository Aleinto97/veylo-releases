//! How letters stand for each other (`GSUB`) and beside each other (`GPOS`): read from a typeface for the glyphs that
//! are kept, and written again for them alone.

use std::collections::{BTreeMap, BTreeSet};

use veylo_base::error::{Context, Result};
use veylo_base::{bail, ensure};

use super::sfnt::{Out, Table, WithParts};
use super::vary::Changes;

type Glyphs = BTreeSet<u16>;
/// A glyph's number in the typeface that is cut, and in the one that is written.
pub type Numbers = BTreeMap<u16, u16>;

/// The glyphs a table is about, in its order.
fn coverage(table: Table<'_>) -> Result<Vec<u16>> {
    let many = usize::from(table.u16(2)?);
    match table.u16(0)? {
        1 => table.numbers(4, many),
        2 => {
            let ranges = (0..many).map(|i| Ok(table.u16(4 + 6 * i)?..=table.u16(6 + 6 * i)?));
            Ok(ranges
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .flatten()
                .collect())
        }
        other => bail!("a list of glyphs of kind {other}"),
    }
}
/// What class each glyph is of; the others are of none (0).
fn classes(table: Option<Table<'_>>) -> Result<BTreeMap<u16, u16>> {
    let Some(table) = table else {
        return Ok(BTreeMap::new());
    };
    match table.u16(0)? {
        1 => {
            let (first, many) = (table.u16(2)?, usize::from(table.u16(4)?));
            Ok((first..).zip(table.numbers(6, many)?).collect())
        }
        2 => {
            let mut all = BTreeMap::new();
            for i in 0..usize::from(table.u16(2)?) {
                let class = table.u16(8 + 6 * i)?;
                all.extend(
                    (table.u16(4 + 6 * i)?..=table.u16(6 + 6 * i)?).map(|glyph| (glyph, class)),
                );
            }
            Ok(all)
        }
        other => bail!("classes of kind {other}"),
    }
}
/// Ranges of glyphs that follow each other and have the same.
fn ranges(all: impl IntoIterator<Item = (u16, u16)>) -> Vec<(u16, u16, u16)> {
    let mut ranges: Vec<(u16, u16, u16)> = Vec::new();
    for (glyph, class) in all {
        match ranges
            .last_mut()
            .filter(|(_, last, of)| glyph == *last + 1 && class == *of)
        {
            Some((_, last, _)) => *last = glyph,
            None => ranges.push((glyph, glyph, class)),
        }
    }
    ranges
}
fn write_coverage(glyphs: &Glyphs) -> Vec<u8> {
    let ranges = ranges(glyphs.iter().map(|glyph| (*glyph, 0)));
    let mut out = Out::default();
    if 3 * ranges.len() < glyphs.len() {
        out.u16(2);
        out.count(&ranges);
        let mut before = 0;
        for (first, last, _) in ranges {
            [first, last, before].into_iter().for_each(|v| out.u16(v));
            before += last - first + 1;
        }
    } else {
        out.u16(1);
        out.u16(glyphs.len() as u16);
        glyphs.iter().for_each(|glyph| out.u16(*glyph));
    }
    out.0
}
fn write_classes(classes: &BTreeMap<u16, u16>) -> Vec<u8> {
    let all = classes.iter().filter(|(_, class)| **class != 0);
    let ranges = ranges(all.map(|(glyph, class)| (*glyph, *class)));
    let mut out = Out::default();
    out.u16(2);
    out.count(&ranges);
    for (first, last, class) in ranges {
        [first, last, class].into_iter().for_each(|v| out.u16(v));
    }
    out.0
}

/// A place on a glyph where another one is set.
type Anchor = Option<(i16, i16)>;
/// Glyphs one behind the other, each one of a set, and what is done then: with which of them, and by which table.
#[derive(Clone)]
struct Rule {
    before: Vec<Glyphs>,
    here: Vec<Glyphs>,
    behind: Vec<Glyphs>,
    does: Vec<(u16, u16)>,
}
#[derive(Clone)]
enum Part {
    /// One glyph for another one.
    One(BTreeMap<u16, u16>),
    /// Several for one.
    Many(BTreeMap<u16, Vec<u16>>),
    /// One for several.
    Ligature(Vec<(Vec<u16>, u16)>),
    Rule(Rule),
    /// Two that stand closer, or farther apart: the first one is so much wider.
    Pairs(BTreeMap<u16, Vec<(u16, i16)>>),
    /// The same by classes of them.
    Classes {
        first: BTreeMap<u16, u16>,
        second: BTreeMap<u16, u16>,
        wider: Vec<Vec<i16>>,
    },
    /// Marks, each of a class with a place on it, and for each class a place on what they are set on.
    Marks {
        marks: BTreeMap<u16, (u16, Anchor)>,
        on: BTreeMap<u16, Vec<Anchor>>,
    },
}
#[derive(Clone)]
struct Lookup {
    kind: u16,
    flags: u16,
    set: u16,
    parts: Vec<Part>,
}
/// A language's name, and its features.
type Language = ([u8; 4], Vec<usize>);
/// All of a table.
pub struct Layout {
    is_places: bool,
    /// The scripts, each with its languages (the first, without a name, is for all others), and the features of each.
    scripts: Vec<([u8; 4], Vec<Language>)>,
    features: Vec<([u8; 4], Vec<u16>)>,
    lookups: BTreeMap<u16, Lookup>,
}

/// A number that may be told of a place, with what changes it.
fn anchor(table: Option<Table<'_>>, changes: &Changes) -> Result<Anchor> {
    let Some(table) = table else { return Ok(None) };
    let (x, y) = (table.i16(2)?, table.i16(4)?);
    Ok(Some(match table.u16(0)? {
        3 => (
            x + changes.get(table.to(6)?)?,
            y + changes.get(table.to(8)?)?,
        ),
        _ => (x, y),
    }))
}
/// How much wider the first of two is: nothing else may be said of them.
fn wider(table: Table<'_>, at: usize, format: u16, changes: &Changes) -> Result<i16> {
    ensure!(format & !0x44 == 0, "pairs of kind {format:#x}");
    let plain = if format & 0x4 != 0 { table.i16(at)? } else { 0 };
    let device = if format & 0x40 != 0 {
        table.to(at + if format & 0x4 != 0 { 2 } else { 0 })?
    } else {
        None
    };
    Ok(plain + changes.get(device)?)
}
fn size(format: u16) -> usize {
    2 * format.count_ones() as usize
}

impl Layout {
    /// Reads the features of these names, and the tables they need.
    pub fn read(
        table: &[u8],
        is_places: bool,
        wanted: &[&[u8; 4]],
        changes: &Changes,
    ) -> Result<Self> {
        let table = Table(table);
        let scripts = table.to(4)?.context("no scripts")?;
        let (features, lookups) = (
            table.to(6)?.context("no features")?,
            table.to(8)?.context("no lookups")?,
        );
        let name = |table: Table<'_>, at: usize| -> Result<[u8; 4]> {
            table
                .0
                .get(at..)
                .and_then(|rest| rest.first_chunk())
                .copied()
                .context("a name")
        };
        // Which features stay, and the number each gets.
        let mut kept = Vec::new();
        let mut numbers = BTreeMap::new();
        for i in 0..features.u16(0)? {
            let at = 2 + 6 * usize::from(i);
            let name = name(features, at)?;
            if !wanted.contains(&&name) {
                continue;
            }
            let feature = features.to(at + 4)?.context("a feature")?;
            let all = feature.numbers(4, feature.u16(2)?.into())?;
            numbers.insert(i, kept.len());
            kept.push((name, all));
        }
        let language = |table: Table<'_>| -> Result<Vec<usize>> {
            let all = table.numbers(6, table.u16(4)?.into())?;
            Ok(all
                .iter()
                .filter_map(|feature| numbers.get(feature))
                .copied()
                .collect())
        };
        let mut all_scripts = Vec::new();
        for i in 0..usize::from(scripts.u16(0)?) {
            let script = scripts.to(2 + 6 * i + 4)?.context("a script")?;
            let mut languages = vec![(
                [0; 4],
                script.to(0)?.map(language).transpose()?.unwrap_or_default(),
            )];
            for i in 0..usize::from(script.u16(2)?) {
                let table = script.to(4 + 6 * i + 4)?.context("a language")?;
                languages.push((name(script, 4 + 6 * i)?, language(table)?));
            }
            all_scripts.push((name(scripts, 2 + 6 * i)?, languages));
        }
        let mut layout = Self {
            is_places,
            scripts: all_scripts,
            lookups: BTreeMap::new(),
            features: kept,
        };
        let mut todo: Vec<u16> = layout
            .features
            .iter()
            .flat_map(|(_, lookups)| lookups)
            .copied()
            .collect();
        while let Some(which) = todo.pop() {
            if layout.lookups.contains_key(&which) {
                continue;
            }
            let lookup = lookups
                .to(2 + 2 * usize::from(which))?
                .context("a lookup")?;
            let lookup = layout.lookup(lookup, changes)?;
            for part in &lookup.parts {
                if let Part::Rule(rule) = part {
                    todo.extend(rule.does.iter().map(|(_, lookup)| lookup));
                }
            }
            layout.lookups.insert(which, lookup);
        }
        Ok(layout)
    }
    fn lookup(&self, table: Table<'_>, changes: &Changes) -> Result<Lookup> {
        let (mut kind, flags, many) = (table.u16(0)?, table.u16(2)?, usize::from(table.u16(4)?));
        let set = if flags & 0x10 != 0 {
            table.u16(6 + 2 * many)?
        } else {
            0
        };
        let (far, mut parts) = (if self.is_places { 9 } else { 7 }, Vec::new());
        for i in 0..many {
            let mut part = table.to(6 + 2 * i)?.context("a part of a lookup")?;
            // (It lies farther than two bytes can say.)
            let mut of = table.u16(0)?;
            if of == far {
                of = part.u16(2)?;
                part = part.at(part.u32(4)?)?;
            }
            kind = of;
            match self.is_places {
                true => parts.extend(places(part, kind, changes)?),
                false => parts.extend(stands_for(part, kind)?),
            }
        }
        // (Rules are written in one way only.)
        if kind == 5 && !self.is_places {
            kind = 6;
        }
        Ok(Lookup {
            kind,
            flags,
            set,
            parts,
        })
    }

    /// Adds to these glyphs whatever can come of them.
    pub fn close(&self, glyphs: &mut Glyphs) {
        loop {
            let before = glyphs.len();
            for part in self.lookups.values().flat_map(|lookup| &lookup.parts) {
                let new: Vec<u16> = match part {
                    Part::One(all) => all
                        .iter()
                        .filter(|(one, _)| glyphs.contains(one))
                        .map(|(_, to)| *to)
                        .collect(),
                    Part::Many(all) => all
                        .iter()
                        .filter(|(one, _)| glyphs.contains(one))
                        .flat_map(|(_, to)| to)
                        .copied()
                        .collect(),
                    Part::Ligature(all) => {
                        let all = all
                            .iter()
                            .filter(|(of, _)| of.iter().all(|one| glyphs.contains(one)));
                        all.map(|(_, to)| *to).collect()
                    }
                    _ => Vec::new(),
                };
                glyphs.extend(new);
            }
            if glyphs.len() == before {
                return;
            }
        }
    }

    /// The same for these glyphs alone, by their new numbers; and the sets of marks that are still asked for.
    pub fn write(&self, numbers: &Numbers, sets: &mut Vec<u16>) -> Result<Vec<u8>> {
        let mut lookups = BTreeMap::new();
        for (which, lookup) in &self.lookups {
            let parts: Vec<Part> = lookup
                .parts
                .iter()
                .filter_map(|part| part.cut(numbers))
                .collect();
            if !parts.is_empty() {
                lookups.insert(
                    *which,
                    Lookup {
                        parts,
                        ..lookup.clone()
                    },
                );
            }
        }
        // (A rule that does nothing any more still keeps the ones behind it from being asked.)
        let new: BTreeMap<u16, u16> = lookups
            .keys()
            .enumerate()
            .map(|(new, old)| (*old, new as u16))
            .collect();
        let mut list = WithParts::default();
        list.head.u16(lookups.len() as u16);
        for lookup in lookups.values() {
            list.part(Some(self.write_lookup(lookup, &new, sets)?));
        }

        let features = self.features.iter().map(|(name, lookups)| {
            let lookups: Vec<u16> = lookups
                .iter()
                .filter_map(|lookup| new.get(lookup))
                .copied()
                .collect();
            (name, lookups)
        });
        let features: Vec<(&[u8; 4], Vec<u16>)> = features.collect();
        let mut all_features = WithParts::default();
        all_features.head.u16(features.len() as u16);
        for (name, lookups) in &features {
            all_features.head.0.extend(*name);
            let mut feature = Out::default();
            feature.u16(0);
            feature.count(lookups);
            lookups.iter().for_each(|lookup| feature.u16(*lookup));
            all_features.part(Some(feature.0));
        }
        let mut scripts = WithParts::default();
        scripts.head.u16(self.scripts.len() as u16);
        for (name, languages) in &self.scripts {
            scripts.head.0.extend(name);
            let write = |features: &Vec<usize>| {
                let mut out = Out::default();
                out.u16(0);
                out.u16(0xffff);
                out.count(features);
                features.iter().for_each(|feature| out.u16(*feature as u16));
                out.0
            };
            let mut script = WithParts::default();
            script.part(Some(write(&languages[0].1)));
            script.head.u16(languages.len() as u16 - 1);
            for (name, features) in &languages[1..] {
                script.head.0.extend(name);
                script.part(Some(write(features)));
            }
            scripts.part(Some(script.end()?));
        }
        let mut table = WithParts::default();
        table.head.u16(1);
        table.head.u16(0);
        table.part(Some(scripts.end()?));
        table.part(Some(all_features.end()?));
        table.part(Some(list.end()?));
        table.end()
    }
    fn write_lookup(
        &self,
        lookup: &Lookup,
        new: &BTreeMap<u16, u16>,
        sets: &mut Vec<u16>,
    ) -> Result<Vec<u8>> {
        let mut out = WithParts::default();
        [lookup.kind, lookup.flags, lookup.parts.len() as u16]
            .into_iter()
            .for_each(|v| out.head.u16(v));
        for part in &lookup.parts {
            out.part(Some(part.write(new)?));
        }
        if lookup.flags & 0x10 != 0 {
            let place = sets
                .iter()
                .position(|set| *set == lookup.set)
                .unwrap_or_else(|| {
                    sets.push(lookup.set);
                    sets.len() - 1
                });
            out.head.u16(place as u16);
        }
        out.end()
    }
}

/// Reads how glyphs stand for others.
fn stands_for(part: Table<'_>, kind: u16) -> Result<Vec<Part>> {
    let covered = || coverage(part.to(2)?.context("no glyphs")?);
    let format = part.u16(0)?;
    Ok(match (kind, format) {
        (1, 1) => {
            let more = part.u16(4)?;
            vec![Part::One(
                covered()?
                    .into_iter()
                    .map(|one| (one, one.wrapping_add(more)))
                    .collect(),
            )]
        }
        (1, 2) => {
            let to = part.numbers(6, part.u16(4)?.into())?;
            vec![Part::One(covered()?.into_iter().zip(to).collect())]
        }
        (2, 1) => {
            let all = covered()?.into_iter().enumerate().map(|(i, one)| {
                let to = part.to(6 + 2 * i)?.context("glyphs for one")?;
                Ok((one, to.numbers(2, to.u16(0)?.into())?))
            });
            vec![Part::Many(all.collect::<Result<_>>()?)]
        }
        (4, 1) => {
            let mut all = Vec::new();
            for (i, first) in covered()?.into_iter().enumerate() {
                let set = part.to(6 + 2 * i)?.context("ligatures")?;
                for i in 0..usize::from(set.u16(0)?) {
                    let one = set.to(2 + 2 * i)?.context("a ligature")?;
                    let rest = one.numbers(4, usize::from(one.u16(2)?).saturating_sub(1))?;
                    all.push(([vec![first], rest].concat(), one.u16(0)?));
                }
            }
            vec![Part::Ligature(all)]
        }
        (5, 3) => {
            let (many, does) = (usize::from(part.u16(2)?), usize::from(part.u16(4)?));
            let here = sets(part, 6, many)?;
            vec![Part::Rule(Rule {
                before: Vec::new(),
                here,
                behind: Vec::new(),
                does: pairs(part, 6 + 2 * many, does)?,
            })]
        }
        (6, 1 | 2) => rules(part, format, covered()?)?
            .into_iter()
            .map(Part::Rule)
            .collect(),
        (6, 3) => {
            let (mut at, mut all) = (2, Vec::new());
            for _ in 0..3 {
                let many = usize::from(part.u16(at)?);
                all.push(sets(part, at + 2, many)?);
                at += 2 + 2 * many;
            }
            let does = pairs(part, at + 2, part.u16(at)?.into())?;
            let [before, here, behind] = <[_; 3]>::try_from(all).ok().context("a rule")?;
            vec![Part::Rule(Rule {
                before,
                here,
                behind,
                does,
            })]
        }
        other => bail!("glyphs that stand for others in the way of {other:?}"),
    })
}
fn pairs(table: Table<'_>, at: usize, many: usize) -> Result<Vec<(u16, u16)>> {
    (0..many)
        .map(|i| Ok((table.u16(at + 4 * i)?, table.u16(at + 4 * i + 2)?)))
        .collect()
}
fn sets(table: Table<'_>, at: usize, many: usize) -> Result<Vec<Glyphs>> {
    let one =
        |i: usize| coverage(table.to(at + 2 * i)?.context("no glyphs")?).map(Glyphs::from_iter);
    (0..many).map(one).collect()
}
/// Rules that are told by glyphs, or by classes of them: each as one of sets of glyphs.
fn rules(part: Table<'_>, format: u16, covered: Vec<u16>) -> Result<Vec<Rule>> {
    let by_class = format == 2;
    let class = |at: usize| {
        if by_class {
            classes(part.to(at)?).map(Some)
        } else {
            Ok(None)
        }
    };
    let [before, here, behind] = [class(4)?, class(6)?, class(8)?];
    // (The glyphs of a class; of none are all the others.)
    let set = |classes: &Option<BTreeMap<u16, u16>>, v: u16| -> Glyphs {
        match classes {
            None => Glyphs::from([v]),
            Some(classes) if v == 0 => (0..=u16::MAX)
                .filter(|glyph| classes.get(glyph).is_none_or(|one| *one == 0))
                .collect(),
            Some(classes) => classes
                .iter()
                .filter(|(_, one)| **one == v)
                .map(|(glyph, _)| *glyph)
                .collect(),
        }
    };
    let from = if by_class { 10 } else { 4 };
    let mut all = Vec::new();
    for i in 0..usize::from(part.u16(from)?) {
        let Some(rules) = part.to(from + 2 + 2 * i)? else {
            continue;
        };
        let first: Glyphs = match by_class {
            true => {
                let of_class = |glyph: &u16| {
                    here.as_ref()
                        .and_then(|all| all.get(glyph))
                        .copied()
                        .unwrap_or(0)
                };
                covered
                    .iter()
                    .filter(|glyph| usize::from(of_class(glyph)) == i)
                    .copied()
                    .collect()
            }
            false => covered.get(i).copied().into_iter().collect(),
        };
        for i in 0..usize::from(rules.u16(0)?) {
            let rule = rules.to(2 + 2 * i)?.context("a rule")?;
            let (mut at, mut lists) = (0, Vec::new());
            for (classes, less) in [(&before, 0), (&here, 1), (&behind, 0)] {
                let many = usize::from(rule.u16(at)?).saturating_sub(less);
                lists.push(
                    rule.numbers(at + 2, many)?
                        .into_iter()
                        .map(|v| set(classes, v))
                        .collect::<Vec<_>>(),
                );
                at += 2 + 2 * many;
            }
            let does = pairs(rule, at + 2, rule.u16(at)?.into())?;
            let [before, rest, behind] = <[_; 3]>::try_from(lists).ok().context("a rule")?;
            all.push(Rule {
                before,
                here: [vec![first.clone()], rest].concat(),
                behind,
                does,
            });
        }
    }
    Ok(all)
}
/// Reads how glyphs stand beside others.
fn places(part: Table<'_>, kind: u16, changes: &Changes) -> Result<Vec<Part>> {
    let covered = |at: usize| coverage(part.to(at)?.context("no glyphs")?);
    Ok(match (kind, part.u16(0)?) {
        (2, format) => {
            let (one, other) = (part.u16(4)?, part.u16(6)?);
            ensure!(other == 0, "pairs that move the second one");
            let firsts = covered(2)?;
            if format == 1 {
                let mut all = BTreeMap::new();
                for (i, first) in firsts.into_iter().enumerate() {
                    let set = part.to(10 + 2 * i)?.context("pairs")?;
                    let row = 2 + size(one);
                    let pairs = (0..usize::from(set.u16(0)?)).map(|i| {
                        let at = 2 + row * i;
                        Ok((set.u16(at)?, wider(set, at + 2, one, changes)?))
                    });
                    all.insert(first, pairs.collect::<Result<_>>()?);
                }
                vec![Part::Pairs(all)]
            } else {
                let (first, second) = (classes(part.to(8)?)?, classes(part.to(10)?)?);
                let (wide, high) = (usize::from(part.u16(14)?), usize::from(part.u16(12)?));
                let row = |row: usize| -> Result<Vec<i16>> {
                    let at = |column: usize| 16 + size(one) * (row * wide + column);
                    (0..wide)
                        .map(|column| wider(part, at(column), one, changes))
                        .collect()
                };
                let first = firsts
                    .into_iter()
                    .map(|glyph| (glyph, first.get(&glyph).copied().unwrap_or(0)));
                let wider = (0..high).map(row).collect::<Result<_>>()?;
                vec![Part::Classes {
                    first: first.collect(),
                    second,
                    wider,
                }]
            }
        }
        (4 | 6, 1) => {
            let (marks, on, many) = (covered(2)?, covered(4)?, usize::from(part.u16(6)?));
            let (of_marks, of_others) = (
                part.to(8)?.context("marks")?,
                part.to(10)?.context("places")?,
            );
            let marks = marks.into_iter().enumerate().map(|(i, mark)| {
                let at = 2 + 4 * i;
                Ok((
                    mark,
                    (of_marks.u16(at)?, anchor(of_marks.to(at + 2)?, changes)?),
                ))
            });
            let on = on.into_iter().enumerate().map(|(i, one)| {
                let at = |class: usize| 2 + 2 * (i * many + class);
                let places = (0..many).map(|class| anchor(of_others.to(at(class))?, changes));
                Ok((one, places.collect::<Result<_>>()?))
            });
            vec![Part::Marks {
                marks: marks.collect::<Result<_>>()?,
                on: on.collect::<Result<_>>()?,
            }]
        }
        // (Marks on ligatures: of those whose marks are kept there are none left.)
        (5, 1) => Vec::new(),
        other => bail!("glyphs that stand beside others in the way of {other:?}"),
    })
}

impl Part {
    /// For the glyphs that are kept, by their new numbers; nothing where it says nothing of them.
    fn cut(&self, numbers: &Numbers) -> Option<Self> {
        let new = |glyph: &u16| numbers.get(glyph).copied();
        let all = |glyphs: &Glyphs| -> Glyphs { glyphs.iter().filter_map(new).collect() };
        Some(match self {
            Self::One(one) => {
                let one: BTreeMap<u16, u16> = one
                    .iter()
                    .filter_map(|(one, to)| Some((new(one)?, new(to)?)))
                    .collect();
                (!one.is_empty()).then_some(Self::One(one))?
            }
            Self::Many(many) => {
                let many = many.iter().filter_map(|(one, to)| {
                    Some((new(one)?, to.iter().map(new).collect::<Option<Vec<u16>>>()?))
                });
                let many: BTreeMap<u16, Vec<u16>> = many.collect();
                (!many.is_empty()).then_some(Self::Many(many))?
            }
            Self::Ligature(ligatures) => {
                let ligatures = ligatures.iter().filter_map(|(of, to)| {
                    Some((of.iter().map(new).collect::<Option<Vec<u16>>>()?, new(to)?))
                });
                let ligatures: Vec<(Vec<u16>, u16)> = ligatures.collect();
                (!ligatures.is_empty()).then_some(Self::Ligature(ligatures))?
            }
            Self::Rule(rule) => {
                let cut = |sets: &[Glyphs]| -> Option<Vec<Glyphs>> {
                    let sets: Vec<Glyphs> = sets.iter().map(all).collect();
                    sets.iter().all(|set| !set.is_empty()).then_some(sets)
                };
                let does = rule.does.clone();
                Self::Rule(Rule {
                    before: cut(&rule.before)?,
                    here: cut(&rule.here)?,
                    behind: cut(&rule.behind)?,
                    does,
                })
            }
            Self::Pairs(pairs) => {
                let pairs = pairs.iter().filter_map(|(first, seconds)| {
                    let seconds = seconds
                        .iter()
                        .filter_map(|(second, wider)| Some((new(second)?, *wider)));
                    let mut seconds: Vec<(u16, i16)> = seconds.collect();
                    seconds.sort_unstable();
                    (!seconds.is_empty()).then_some((new(first)?, seconds))
                });
                let pairs: BTreeMap<u16, Vec<(u16, i16)>> = pairs.collect();
                (!pairs.is_empty()).then_some(Self::Pairs(pairs))?
            }
            Self::Classes {
                first,
                second,
                wider,
            } => {
                let kept = |classes: &BTreeMap<u16, u16>| -> BTreeMap<u16, u16> {
                    classes
                        .iter()
                        .filter_map(|(glyph, class)| Some((new(glyph)?, *class)))
                        .collect()
                };
                let (mut first, mut second) = (kept(first), kept(second));
                // Classes nobody is of any more go, and the others move up. (The first is whoever is of none.)
                let renumber = |classes: &mut BTreeMap<u16, u16>| -> Vec<usize> {
                    let left: BTreeSet<u16> = classes.values().copied().chain([0]).collect();
                    let left: Vec<u16> = left.into_iter().collect();
                    for class in classes.values_mut() {
                        *class = left.iter().position(|one| one == class).unwrap_or(0) as u16;
                    }
                    left.into_iter().map(usize::from).collect()
                };
                let (rows, columns) = (renumber(&mut first), renumber(&mut second));
                let wider = rows
                    .iter()
                    .map(|row| columns.iter().map(|column| wider[*row][*column]).collect());
                let wider: Vec<Vec<i16>> = wider.collect();
                (!first.is_empty()).then_some(Self::Classes {
                    first,
                    second,
                    wider,
                })?
            }
            Self::Marks { marks, on } => {
                let marks: BTreeMap<u16, (u16, Anchor)> = marks
                    .iter()
                    .filter_map(|(mark, of)| Some((new(mark)?, *of)))
                    .collect();
                let left: BTreeSet<u16> = marks.values().map(|(class, _)| *class).collect();
                let on = on.iter().filter_map(|(one, places)| {
                    let places: Vec<Anchor> = left
                        .iter()
                        .map(|class| places[usize::from(*class)])
                        .collect();
                    places
                        .iter()
                        .any(Option::is_some)
                        .then_some((new(one)?, places))
                });
                let on: BTreeMap<u16, Vec<Anchor>> = on.collect();
                let place =
                    |class: u16| left.iter().position(|one| *one == class).unwrap_or(0) as u16;
                let marks = marks
                    .into_iter()
                    .map(|(mark, (class, at))| (mark, (place(class), at)))
                    .collect();
                (!on.is_empty()).then_some(Self::Marks { marks, on })?
            }
        })
    }

    fn write(&self, lookups: &BTreeMap<u16, u16>) -> Result<Vec<u8>> {
        let mut out = WithParts::default();
        let covered =
            |glyphs: &mut dyn Iterator<Item = u16>| Some(write_coverage(&glyphs.collect()));
        match self {
            Self::One(one) => {
                out.head.u16(2);
                out.part(covered(&mut one.keys().copied()));
                out.head.u16(one.len() as u16);
                one.values().for_each(|to| out.head.u16(*to));
            }
            Self::Many(many) => {
                out.head.u16(1);
                out.part(covered(&mut many.keys().copied()));
                out.head.u16(many.len() as u16);
                for to in many.values() {
                    let mut all = Out::default();
                    all.count(to);
                    to.iter().for_each(|glyph| all.u16(*glyph));
                    out.part(Some(all.0));
                }
            }
            Self::Ligature(ligatures) => {
                // (By the first of each; those of one stay in their order.)
                let mut sets: BTreeMap<u16, Vec<(&[u16], u16)>> = BTreeMap::new();
                for (of, to) in ligatures {
                    sets.entry(of[0]).or_default().push((&of[1..], *to));
                }
                out.head.u16(1);
                out.part(covered(&mut sets.keys().copied()));
                out.head.u16(sets.len() as u16);
                for ligatures in sets.values() {
                    let mut set = WithParts::default();
                    set.head.count(ligatures);
                    for (rest, to) in ligatures {
                        let mut one = Out::default();
                        one.u16(*to);
                        one.u16(rest.len() as u16 + 1);
                        rest.iter().for_each(|glyph| one.u16(*glyph));
                        set.part(Some(one.0));
                    }
                    out.part(Some(set.end()?));
                }
            }
            Self::Rule(rule) => {
                out.head.u16(3);
                for sets in [&rule.before, &rule.here, &rule.behind] {
                    out.head.count(sets);
                    sets.iter()
                        .for_each(|set| out.part(Some(write_coverage(set))));
                }
                let does = rule
                    .does
                    .iter()
                    .filter_map(|(which, lookup)| Some((which, lookups.get(lookup)?)));
                let does: Vec<(&u16, &u16)> = does.collect();
                out.head.count(&does);
                for (which, lookup) in does {
                    out.head.u16(*which);
                    out.head.u16(*lookup);
                }
            }
            Self::Pairs(pairs) => {
                out.head.u16(1);
                out.part(covered(&mut pairs.keys().copied()));
                [4, 0, pairs.len() as u16]
                    .into_iter()
                    .for_each(|v| out.head.u16(v));
                for seconds in pairs.values() {
                    let mut set = Out::default();
                    set.count(seconds);
                    for (second, wider) in seconds {
                        set.u16(*second);
                        set.i16(*wider);
                    }
                    out.part(Some(set.0));
                }
            }
            Self::Classes {
                first,
                second,
                wider,
            } => {
                out.head.u16(2);
                out.part(covered(&mut first.keys().copied()));
                out.head.u16(4);
                out.head.u16(0);
                out.part(Some(write_classes(first)));
                out.part(Some(write_classes(second)));
                out.head.count(wider);
                out.head.u16(wider[0].len() as u16);
                wider
                    .iter()
                    .flatten()
                    .for_each(|wider| out.head.i16(*wider));
            }
            Self::Marks { marks, on } => {
                let place = |place: Anchor| {
                    let (x, y) = place?;
                    let mut out = Out::default();
                    out.u16(1);
                    out.i16(x);
                    out.i16(y);
                    Some(out.0)
                };
                let many = on.values().next().map_or(0, Vec::len);
                out.head.u16(1);
                out.part(covered(&mut marks.keys().copied()));
                out.part(covered(&mut on.keys().copied()));
                out.head.u16(many as u16);
                let mut all = WithParts::default();
                all.head.u16(marks.len() as u16);
                for (class, at) in marks.values() {
                    all.head.u16(*class);
                    all.part(place(*at));
                }
                out.part(Some(all.end()?));
                let mut all = WithParts::default();
                all.head.u16(on.len() as u16);
                on.values().flatten().for_each(|at| all.part(place(*at)));
                out.part(Some(all.end()?));
            }
        }
        out.end()
    }
}

/// What kind each glyph is (`GDEF`): a letter, a ligature, a mark; of which class the marks are; and sets of marks.
pub fn kinds(gdef: &[u8], numbers: &Numbers, sets: &[u16]) -> Result<Vec<u8>> {
    let table = Table(gdef);
    let new = |classes: BTreeMap<u16, u16>| -> BTreeMap<u16, u16> {
        classes
            .iter()
            .filter_map(|(glyph, class)| Some((*numbers.get(glyph)?, *class)))
            .collect()
    };
    let (kinds, marks) = (new(classes(table.to(4)?)?), new(classes(table.to(10)?)?));
    let mut out = WithParts::default();
    out.head.u16(1);
    out.head.u16(if sets.is_empty() { 0 } else { 2 });
    out.part(Some(write_classes(&kinds)));
    out.part(None);
    out.part(None);
    out.part((!marks.is_empty()).then(|| write_classes(&marks)));
    if !sets.is_empty() {
        let all = table.to(12)?.context("no sets of marks")?;
        let mut written = Out::default();
        written.u16(1);
        written.count(sets);
        let (mut at, mut parts) = (4 + 4 * sets.len(), Vec::new());
        for set in sets {
            let set = all.at(all.u32(4 + 4 * usize::from(*set))?)?;
            let set: Glyphs = coverage(set)?
                .iter()
                .filter_map(|glyph| numbers.get(glyph))
                .copied()
                .collect();
            let set = write_coverage(&set);
            written.0.extend((at as u32).to_be_bytes());
            at += set.len();
            parts.extend(set);
        }
        written.0.extend(parts);
        out.part(Some(written.0));
    }
    out.end()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_of_glyphs_come_back() {
        for glyphs in [vec![1, 2, 3, 4, 5, 6, 9], vec![1, 5, 9]] {
            let written = write_coverage(&glyphs.iter().copied().collect());
            assert_eq!(coverage(Table(&written)).unwrap(), glyphs);
        }
        let all = BTreeMap::from([(3, 1), (4, 1), (5, 2), (9, 1)]);
        assert_eq!(classes(Some(Table(&write_classes(&all)))).unwrap(), all);
    }
    #[test]
    fn what_is_cut_says_the_same_of_those_that_stay() {
        let numbers = Numbers::from([(10, 1), (11, 2), (20, 3), (21, 4)]);
        let wider = vec![vec![0, 1, 2], vec![3, 4, 5], vec![6, 7, 8]];
        let classes = Part::Classes {
            first: BTreeMap::from([(10, 2), (12, 1)]),
            second: BTreeMap::from([(20, 2), (22, 1)]),
            wider,
        };
        let Some(Part::Classes {
            first,
            second,
            wider,
        }) = classes.cut(&numbers)
        else {
            panic!()
        };
        assert_eq!(
            (first, second),
            (BTreeMap::from([(1, 1)]), BTreeMap::from([(3, 1)]))
        );
        assert_eq!(wider, [[0, 2], [6, 8]]);
        let rule = Rule {
            before: vec![Glyphs::from([10, 12])],
            here: vec![Glyphs::from([11])],
            behind: Vec::new(),
            does: vec![(0, 7)],
        };
        let Some(Part::Rule(cut)) = Part::Rule(rule.clone()).cut(&numbers) else {
            panic!()
        };
        assert_eq!(
            (&cut.before[0], &cut.here[0]),
            (&Glyphs::from([1]), &Glyphs::from([2]))
        );
        let gone = Rule {
            here: vec![Glyphs::from([13])],
            ..rule
        };
        assert!(Part::Rule(gone).cut(&numbers).is_none());
    }
}
