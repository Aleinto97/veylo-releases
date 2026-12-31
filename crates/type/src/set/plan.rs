//! Which rules of a typeface apply to a script, in which order, and to which letters.

use crate::file::Numbers;
use crate::set::rules::How;

/// How a feature is asked for.
pub mod ask {
    /// For every letter; else only for those it is asked for.
    pub const ALL: u8 = 1;
    /// Something else is done where the typeface does not have it.
    pub const ELSE: u8 = 2;
    /// Joiners in the text are in its way; non-joiners beside it are.
    pub const JOINERS: u8 = 4;
    pub const NON_JOINERS: u8 = 16;
    /// Nothing outside of the syllable counts.
    pub const SYLLABLE: u8 = 8;
}

/// What is done between two stages: a script's own order of the letters.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pause {
    Nothing,
    /// One of the scripts' own steps, by its number; see `scripts::pause`.
    Step(u8),
}

#[derive(Clone, Copy, Debug)]
struct Asked {
    name: [u8; 4],
    ask: u8,
    most: u32,
    value: u32,
    stage: [usize; 2],
}
/// Collects what is asked for.
#[derive(Default)]
pub struct Wishes {
    asked: Vec<Asked>,
    stage: usize,
    pauses: Vec<Pause>,
}
impl Wishes {
    pub fn add(&mut self, name: &[u8; 4], ask: u8, value: u32) {
        self.asked.push(Asked {
            name: *name,
            ask,
            most: value,
            value: if ask & ask::ALL != 0 { value } else { 0 },
            stage: [self.stage, 0],
        });
    }
    pub fn enable(&mut self, name: &[u8; 4], ask: u8) {
        self.add(name, ask | ask::ALL, 1);
    }
    pub fn disable(&mut self, name: &[u8; 4]) {
        self.add(name, ask::ALL, 0);
    }
    /// What was asked for until now is done before what comes.
    pub fn pause(&mut self, pause: Pause) {
        self.pauses.push(pause);
        self.stage += 1;
    }
}

/// A feature that the typeface has, or that something else is done for.
#[derive(Clone, Copy, Debug)]
struct Feature {
    name: [u8; 4],
    index: [Option<u16>; 2],
    mask: u32,
    one: u32,
    stage: usize,
}
/// What is done for a script, of `GSUB` and of `GPOS`.
#[derive(Default, Debug)]
pub struct Plan {
    /// The script the typeface has it under.
    pub script: [Option<[u8; 4]>; 2],
    /// Every letter has these bits.
    pub mask: u32,
    features: Vec<Feature>,
    /// The lookups of each stage, and what is done after it.
    pub swaps: Vec<(Vec<How>, Pause)>,
    pub places: Vec<How>,
}
const EVERY: u32 = 1 << 31;

/// The script and the language of a table, by the first of these names that it has.
#[derive(Clone, Copy)]
struct Chosen<'a> {
    table: &'a [u8],
    name: [u8; 4],
    /// Its features: which one is always there, and the list of the others.
    language: Option<&'a [u8]>,
}
fn choose<'a>(table: Option<&'a [u8]>, names: &[[u8; 4]]) -> Option<Chosen<'a>> {
    let table = table?;
    let scripts = table.to16(4)?;
    let find = |name: &[u8; 4]| {
        let many = usize::from(scripts.u16(0)?);
        let mut rows = (0..many).filter_map(|i| scripts.part(2 + 6 * i, 6));
        scripts.from(rows.find(|row| row.starts_with(name))?.u16(4)?.into())
    };
    let others = [*b"DFLT", *b"dflt", *b"latn"];
    let (name, script) = names
        .iter()
        .chain(&others)
        .find_map(|name| Some((*name, find(name)?)))?;
    Some(Chosen {
        table,
        name,
        language: script.to16(0),
    })
}
impl Chosen<'_> {
    fn feature(&self, index: u16) -> Option<(&[u8], &[u8])> {
        let features = self.table.to16(6)?;
        let row = features.part(2 + 6 * usize::from(index), 6)?;
        Some((row, features.from(row.u16(4)?.into())?))
    }
    fn find(&self, name: &[u8; 4]) -> Option<u16> {
        let language = self.language?;
        let mut its = (0..usize::from(language.u16(4)?)).filter_map(|i| language.u16(6 + 2 * i));
        its.find(|index| {
            self.feature(*index)
                .is_some_and(|(row, _)| row.starts_with(name))
        })
    }
    fn required(&self) -> Option<(u16, [u8; 4])> {
        let index = self.language?.u16(2).filter(|index| *index != 0xffff)?;
        Some((index, *self.feature(index)?.0.first_chunk()?))
    }
    fn lookups(&self, index: u16) -> impl Iterator<Item = u16> + '_ {
        let feature = self.feature(index).map(|(_, feature)| feature);
        let many = feature.and_then(|feature| feature.u16(2)).unwrap_or(0);
        (0..usize::from(many)).filter_map(move |i| feature?.u16(4 + 2 * i))
    }
}
/// What a script is called in the tables, the newest way first.
pub fn names(script: [u8; 4]) -> Vec<[u8; 4]> {
    let newer: &[&[u8; 4]] = match &script {
        b"Beng" => &[b"bng3", b"bng2"],
        b"Deva" => &[b"dev3", b"dev2"],
        b"Gujr" => &[b"gjr3", b"gjr2"],
        b"Guru" => &[b"gur3", b"gur2"],
        b"Knda" => &[b"knd3", b"knd2"],
        b"Mlym" => &[b"mlm3", b"mlm2"],
        b"Orya" => &[b"ory3", b"ory2"],
        b"Taml" => &[b"tml3", b"tml2"],
        b"Telu" => &[b"tel3", b"tel2"],
        b"Mymr" => &[b"mym2"],
        _ => &[],
    };
    let old = match &script {
        b"Zyyy" | b"Zinh" | b"Zzzz" => return Vec::new(),
        b"Hira" => *b"kana",
        b"Laoo" => *b"lao ",
        b"Yiii" => *b"yi  ",
        b"Nkoo" => *b"nko ",
        b"Vaii" => *b"vai ",
        script => script.map(|b| b.to_ascii_lowercase()),
    };
    newer.iter().map(|name| **name).chain([old]).collect()
}

/// The script of the substitutions that a typeface has for this one.
pub fn script(table: Option<&[u8]>, names: &[[u8; 4]]) -> Option<[u8; 4]> {
    choose(table, names).map(|chosen| chosen.name)
}
impl Plan {
    /// `tables`: `GSUB` and `GPOS`.
    pub fn new(tables: [Option<&[u8]>; 2], names: &[[u8; 4]], mut wishes: Wishes) -> Self {
        let chosen = tables.map(|table| choose(table, names));
        wishes.pause(Pause::Nothing);
        // What is asked for twice is asked for once; the last one counts.
        let mut asked: Vec<Asked> = Vec::with_capacity(wishes.asked.len());
        wishes.asked.sort_by_key(|its| its.name);
        for its in wishes.asked {
            match asked.last_mut().filter(|last| last.name == its.name) {
                Some(last) => {
                    if its.ask & ask::ALL != 0 {
                        last.ask |= ask::ALL;
                        (last.most, last.value) = (its.most, its.value);
                    } else {
                        last.ask &= !ask::ALL;
                        last.most = last.most.max(its.most);
                    }
                    last.ask |= its.ask & ask::ELSE;
                    last.stage[0] = last.stage[0].min(its.stage[0]);
                }
                None => asked.push(its),
            }
        }
        let mut mask = EVERY;
        let mut bit = 1;
        let mut features = Vec::new();
        let required = chosen.map(|chosen| chosen.and_then(|chosen| chosen.required()));
        let mut required_stage = 0;
        let mut whys: [Vec<(usize, u16, How)>; 2] = Default::default();
        for its in asked {
            // (Those that are set for all letters need no bits of their own.)
            let is_plain = its.ask & ask::ALL != 0 && its.most == 1;
            let bits = if is_plain {
                0
            } else {
                32 - its.most.leading_zeros()
            };
            if its.most == 0 || bit + bits >= 31 {
                continue;
            }
            if required[0].is_some_and(|(_, name)| name == its.name) {
                required_stage = its.stage[0];
            }
            let index = chosen.map(|chosen| chosen.and_then(|chosen| chosen.find(&its.name)));
            if index == [None; 2] && its.ask & ask::ELSE == 0 {
                continue;
            }
            let (its_mask, one) = if is_plain {
                (EVERY, EVERY)
            } else {
                let its_mask = ((1 << bits) - 1) << bit;
                mask |= its.value << bit & its_mask;
                (its_mask, 1 << bit)
            };
            bit += bits;
            features.push(Feature {
                name: its.name,
                index,
                mask: its_mask,
                one,
                stage: its.stage[0],
            });
            for (which, index) in index.into_iter().enumerate() {
                let Some(index) = index else { continue };
                let how = How {
                    index: 0,
                    mask: its_mask,
                    over_non_joiner: its.ask & ask::NON_JOINERS == 0,
                    over_joiner: its.ask & ask::JOINERS == 0,
                    in_syllable: its.ask & ask::SYLLABLE != 0,
                };
                whys[which].push((its.stage[which], index, how));
            }
        }
        let every = How {
            index: 0,
            mask: EVERY,
            over_non_joiner: true,
            over_joiner: true,
            in_syllable: false,
        };
        for (which, required) in required.into_iter().enumerate() {
            if let Some((index, _)) = required {
                let stage = if which == 0 { required_stage } else { 0 };
                whys[which].push((stage, index, every));
            }
        }
        let lookups = |which: usize, stage: usize| {
            let Some(chosen) = &chosen[which] else {
                return Vec::new();
            };
            let its = whys[which].iter().filter(|why| why.0 == stage);
            let mut all: Vec<How> = its
                .flat_map(|(_, index, how)| {
                    chosen.lookups(*index).map(|index| How { index, ..*how })
                })
                .collect();
            all.sort_by_key(|how| how.index);
            // One lookup of two features is applied once, to the letters of both.
            all.dedup_by(|its, first| {
                let is_same = its.index == first.index;
                if is_same {
                    first.mask |= its.mask;
                    first.over_non_joiner &= its.over_non_joiner;
                    first.over_joiner &= its.over_joiner;
                }
                is_same
            });
            all
        };
        let stages = wishes.pauses.iter().enumerate();
        Self {
            script: chosen.map(|chosen| chosen.map(|chosen| chosen.name)),
            mask,
            features,
            swaps: stages
                .map(|(stage, pause)| (lookups(0, stage), *pause))
                .collect(),
            places: lookups(1, 0),
        }
    }
    fn feature(&self, name: &[u8; 4]) -> Option<&Feature> {
        self.features.iter().find(|its| its.name == *name)
    }
    /// The bits by which letters ask for a feature; 0: there is none.
    pub fn bits(&self, name: &[u8; 4]) -> u32 {
        self.feature(name).map_or(0, |its| its.one)
    }
    pub fn whole_mask(&self, name: &[u8; 4]) -> u32 {
        self.feature(name).map_or(0, |its| its.mask)
    }
    /// Whether substitutions (or placements) have it.
    pub fn has(&self, name: &[u8; 4], is_place: bool) -> bool {
        self.feature(name)
            .is_some_and(|its| its.index[usize::from(is_place)].is_some())
    }
    /// The lookups that are applied together with a feature.
    pub fn stage_of(&self, name: &[u8; 4]) -> &[How] {
        let stage = self.feature(name).and_then(|its| self.swaps.get(its.stage));
        stage.map_or(&[], |(hows, _)| hows)
    }
}
