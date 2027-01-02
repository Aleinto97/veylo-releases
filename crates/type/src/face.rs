//! One typeface: what is known of it from the beginning, and its glyphs.

use std::ops::Range;

use crate::cff::Cff;
use crate::file::{Data, Numbers, Tables};
use crate::glyf::{self, Glyphs};
use crate::letters::Letters;
use crate::outline::Outline;

/// How far a line of text goes up and down, and what is free between two; in the typeface's own units.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub struct Measures {
    pub up: f32,
    /// Below zero.
    pub down: f32,
    pub gap: f32,
}

/// How the glyphs are drawn.
#[derive(Clone, Debug)]
enum Drawn {
    Points {
        glyf: Range<usize>,
        loca: Range<usize>,
        is_long: bool,
    },
    Program {
        table: Range<usize>,
        read: Box<Cff>,
    },
    /// Pictures alone, or nothing at all.
    Not,
}

pub struct Face {
    data: Data,
    tables: Tables,
    units: f32,
    many: u16,
    letters: Letters,
    cmap: Range<usize>,
    hmtx: Range<usize>,
    wide: u16,
    measures: Measures,
    drawn: Drawn,
    pub(crate) kept: crate::set::Kept,
}
impl Face {
    /// `None` for what is no typeface, or has no letters.
    pub fn read(data: Data, index: u32) -> Option<Self> {
        let file = (*data).as_ref();
        let tables = Tables::read(file, index)?;
        let table = |name: &[u8; 4]| tables.place(name).and_then(|place| file.get(place));
        let head = table(b"head")?;
        let hhea = table(b"hhea")?;
        let units = head.u16(18).filter(|units| *units > 0)?;
        let cmap = tables.place(b"cmap")?;
        let letters = Letters::read(file.get(cmap.clone())?)?;
        let program = tables.place(b"CFF2").or_else(|| tables.place(b"CFF "));
        let drawn = match (tables.place(b"glyf"), tables.place(b"loca"), program) {
            (Some(glyf), Some(loca), _) => Drawn::Points {
                glyf,
                loca,
                is_long: head.u16(50)? != 0,
            },
            (_, _, Some(table)) => {
                let read = Cff::read(file.get(table.clone())?).map(Box::new);
                read.map_or(Drawn::Not, |read| Drawn::Program { table, read })
            }
            _ => Drawn::Not,
        };
        let many = match (table(b"maxp").and_then(|maxp| maxp.u16(4)), &drawn) {
            (Some(many), _) => many,
            (None, Drawn::Program { read, .. }) => u16::try_from(read.many()).ok()?,
            _ => return None,
        };
        Some(Self {
            units: units.into(),
            many,
            letters,
            cmap,
            hmtx: tables.place(b"hmtx").unwrap_or_default(),
            wide: hhea.u16(34)?,
            measures: measures(hhea, table(b"OS/2")).unwrap_or_default(),
            drawn,
            tables,
            data,
            kept: Default::default(),
        })
    }
    fn file(&self) -> &[u8] {
        (*self.data).as_ref()
    }
    pub(crate) fn table(&self, name: &[u8; 4]) -> Option<&[u8]> {
        self.file().get(self.tables.place(name)?)
    }
    /// How many units the size of the text has.
    pub fn units(&self) -> f32 {
        self.units
    }
    pub fn many(&self) -> u16 {
        self.many
    }
    pub fn measures(&self) -> Measures {
        self.measures
    }
    /// One of its names, by its number: 1 is the family's, 6 the one by which PostScript knows it.
    pub fn name(&self, which: u16) -> Option<String> {
        let table = self.table(b"name")?;
        let many = usize::from(table.u16(2)?);
        let texts = table.to16(4)?;
        let rows = (0..many).filter_map(|i| table.part(6 + 12 * i, 12));
        let read = |row: &[u8]| {
            let bytes = texts.part(row.u16(10)?.into(), row.u16(8)?.into())?;
            // (Old names for the Mac are written in one byte a letter, all others in two.)
            Some(match row.u16(0)? {
                1 => bytes.iter().map(|byte| char::from(*byte)).collect(),
                _ => {
                    let letters = bytes
                        .chunks_exact(2)
                        .map(|b| u16::from_be_bytes([b[0], b[1]]));
                    char::decode_utf16(letters)
                        .map(|c| c.unwrap_or('\u{fffd}'))
                        .collect()
                }
            })
        };
        rows.filter(|row| row.u16(6) == Some(which)).find_map(read)
    }
    /// The glyph of a letter; none where the typeface does not have it.
    pub fn glyph(&self, c: char) -> Option<u16> {
        let look = |c: char| self.letters.glyph(self.file().get(self.cmap.clone())?, c);
        match self.kept.quick(look).get(c as usize) {
            Some(known) => *known,
            None => look(c),
        }
    }
    /// See [`Letters::chosen`].
    pub fn glyph_chosen(&self, c: char, by: char) -> Option<Option<u16>> {
        self.letters
            .chosen(self.file().get(self.cmap.clone())?, c, by)
    }
    /// Every letter it has.
    pub fn letters(&self) -> Vec<char> {
        let table = self.file().get(self.cmap.clone()).unwrap_or_default();
        self.letters.all(table)
    }
    fn wide(&self) -> glyf::Measures<'_> {
        glyf::Measures {
            table: self.file().get(self.hmtx.clone()).unwrap_or_default(),
            many: self.wide,
        }
    }
    /// How far to go after a glyph, in the typeface's own units.
    pub fn advance(&self, glyph: u16) -> f32 {
        match glyph < self.many {
            true => self.wide().advance(glyph).into(),
            false => 0.,
        }
    }
    pub fn outline(&self, glyph: u16) -> Option<Outline> {
        self.strokes(glyph).map(|(outline, _)| outline)
    }
    /// The outline, and the flat strokes its program tells of.
    pub fn strokes(&self, glyph: u16) -> Option<(Outline, Vec<[f32; 2]>)> {
        if glyph >= self.many {
            return None;
        }
        let file = self.file();
        match &self.drawn {
            Drawn::Points {
                glyf,
                loca,
                is_long,
            } => {
                let glyphs = Glyphs {
                    glyf: file.get(glyf.clone())?,
                    loca: file.get(loca.clone())?,
                    is_long: *is_long,
                    measures: self.wide(),
                };
                Some((glyphs.outline(glyph)?, Vec::new()))
            }
            Drawn::Program { table, read } => read.outline(file.get(table.clone())?, glyph),
            Drawn::Not => None,
        }
    }
}

fn measures(hhea: &[u8], os2: Option<&[u8]>) -> Option<Measures> {
    let read = |table: &[u8], at: usize| {
        Some(Measures {
            up: table.i16(at)?.into(),
            down: table.i16(at + 2)?.into(),
            gap: table.i16(at + 4)?.into(),
        })
    };
    let is_any = |its: &Measures| its.up != 0. || its.down != 0.;
    let typed = os2.and_then(|os2| read(os2, 68));
    // The typeface itself may say which of them is meant.
    let is_typed = os2
        .and_then(|os2| os2.u16(62))
        .is_some_and(|flags| flags & 0x80 != 0);
    if let (true, Some(typed)) = (is_typed, typed) {
        return Some(typed);
    }
    let windows = || {
        let os2 = os2?;
        Some(Measures {
            up: os2.u16(74)?.into(),
            down: -f32::from(os2.u16(76)?),
            gap: 0.,
        })
    };
    let first = read(hhea, 4).filter(is_any);
    first.or(typed.filter(is_any)).or_else(windows)
}
