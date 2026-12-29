//! What a picture leaves for those that are read after it: what the odds of its symbols came to, its
//! segments, and how its blocks moved (sections 7.4 and 7.20). To read a picture takes these of others,
//! and nothing else.

use std::sync::{Arc, OnceLock};

use super::field::{Field, Left};
use super::odds::Odds;
use super::read::{Column, Place, Rules};
use crate::bitstream::av1::{Av1FrameHeader, Av1SequenceHeader, PRIMARY_REF_NONE};

/// (Each is there once it is known. Whatever happens, all of them are in the end.)
#[derive(Default)]
pub(super) struct Told {
    /// How large the picture is, in blocks of 4 x 4 of luma.
    rows: u32,
    columns: u32,
    odds: OnceLock<Arc<Odds>>,
    /// `None`: all of it is of the first one.
    segments: OnceLock<Option<Arc<Vec<u8>>>>,
    /// `None` where nothing moves.
    left: OnceLock<Option<Left>>,
}
impl Told {
    pub fn new(header: &Av1FrameHeader) -> Self {
        Self {
            rows: header.mi_rows,
            columns: header.mi_cols,
            ..Self::default()
        }
    }
    /// All that it has to tell is there.
    pub fn there(&self) -> bool {
        // (This comes last.)
        self.left.get().is_some()
    }
    /// Says nothing more: nobody may wait for what never comes.
    pub fn end(&self) {
        let _ = self.odds.set(Odds::first(0).into());
        let _ = self.segments.set(None);
        let _ = self.left.set(None);
    }
}

/// The pictures one is made from.
pub(super) struct Others<'a> {
    /// The seven that its blocks may be taken from, and how large each is.
    pub told: [Option<&'a Told>; 7],
    pub sizes: [[u32; 2]; 7],
}

/// Makes ready to read the tiles of a picture, whose others have told all they had to. `odds`: what
/// every tile begins with. Says what goes for all of them.
pub(super) fn begin(
    header: &Av1FrameHeader,
    sequence: &Arc<Av1SequenceHeader>,
    others: &Others,
    columns: &mut Vec<Column>,
    odds: &mut Option<Box<Odds>>,
) -> Rules {
    // What it begins with, of one of the others or of none.
    let from = match header.primary_ref_frame {
        PRIMARY_REF_NONE => None,
        i => others.told[usize::from(i).min(6)],
    };
    let odds = match (from, odds) {
        (Some(from), Some(odds)) => {
            (**odds).clone_from(from.odds.wait());
            odds.begin();
            odds
        }
        (Some(from), none) => {
            let odds = none.insert(Box::new(Odds::clone(from.odds.wait())));
            odds.begin();
            odds
        }
        (None, odds) => odds.insert(Odds::first(header.quant.base_q_idx)),
    };
    let segments = from
        .filter(|from| {
            let same = (from.rows, from.columns) == (header.mi_rows, header.mi_cols);
            header.segmentation.enabled && same
        })
        .and_then(|from| from.segments.wait().clone());
    let field = match header.use_ref_frame_mvs {
        true => {
            let left = others.told.map(|told| told?.left.wait().as_ref());
            Field::new(header, sequence, left)
        }
        false => Field::default(),
    };
    let info = &header.tile_info;
    let ranges = |starts: &[u32]| -> Vec<_> {
        let pairs = starts.windows(2);
        pairs.map(|w| w[0] as usize..w[1] as usize).collect()
    };
    let (across, down) = (ranges(&info.mi_col_starts), ranges(&info.mi_row_starts));
    let tiles = down.iter().flat_map(|rows| {
        across.iter().map(|columns| Place {
            rows: rows.clone(),
            columns: columns.clone(),
        })
    });
    let tiles: Vec<Place> = tiles.collect();
    columns.resize_with(tiles.len(), Column::default);
    for (column, place) in columns.iter_mut().zip(&tiles) {
        column.begin(place.clone(), header.segmentation.enabled, odds);
    }
    Rules::new(
        header.clone(),
        Arc::clone(sequence),
        others.sizes,
        field,
        segments,
        tiles,
    )
}
/// Once they are read: what the picture leaves. `odds`: what they began with.
pub(super) fn end(rules: &Rules, columns: &[Column], odds: &Odds, told: &Told) {
    let header = &rules.header;
    let last = columns.get(header.tile_info.context_update_tile_id as usize);
    let last = last.filter(|_| !header.disable_frame_end_update_cdf);
    let odds = last
        .and_then(|column| column.odds.as_deref())
        .unwrap_or(odds);
    let _ = told.odds.set(Arc::new(odds.clone()));
    let _ = told.segments.set(match &header.segmentation {
        of if !of.enabled => None,
        of if !of.update_map => rules.before.clone(),
        _ => {
            let (rows, all) = (header.mi_rows as usize, header.mi_cols as usize);
            let mut map = vec![0; rows * all];
            for column in columns {
                let Place { rows, columns } = &column.place;
                let lines = map[rows.start * all..].chunks_exact_mut(all);
                let own = column.segments.chunks_exact(columns.len().max(1));
                for (line, own) in lines.zip(own) {
                    line[columns.clone()].copy_from_slice(own);
                }
            }
            Some(Arc::new(map))
        }
    });
    let _ = told.left.set((!header.is_intra()).then(|| {
        let mut left = Left::new(header);
        for column in columns {
            let Place { rows, columns } = column.place.clone();
            left.note(&column.left, rows, columns);
        }
        left
    }));
}
