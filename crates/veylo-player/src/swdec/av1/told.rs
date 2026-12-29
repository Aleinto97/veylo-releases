//! What a picture leaves for those that are read after it: what the odds of its symbols came to, its
//! segments, and how its blocks moved (sections 7.4 and 7.20). And the reading of a picture, which
//! waits for these of others and for nothing else.

use std::sync::{Arc, OnceLock};

use super::field::{Field, Left};
use super::odds::Odds;
use super::read::{Column, Rules};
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

/// Reads all tiles of a picture. `tiles`: the bytes of each, as far as they came.
pub(super) fn read(
    header: &Av1FrameHeader,
    sequence: &Arc<Av1SequenceHeader>,
    others: &Others,
    tiles: &[&[u8]],
    columns: &mut Vec<Column>,
    told: &Told,
) -> Rules {
    // What it begins with, of one of the others or of none.
    let from = match header.primary_ref_frame {
        PRIMARY_REF_NONE => None,
        i => others.told[usize::from(i).min(6)],
    };
    let odds = match from {
        Some(from) => {
            let mut odds = Odds::clone(from.odds.wait());
            odds.begin();
            Box::new(odds)
        }
        None => Odds::first(header.quant.base_q_idx),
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
    let rules = Rules::new(
        header.clone(),
        Arc::clone(sequence),
        others.sizes,
        field,
        segments.clone(),
    );

    let info = &header.tile_info;
    let ranges = |starts: &[u32]| -> Vec<_> {
        let pairs = starts.windows(2);
        pairs.map(|w| w[0] as usize..w[1] as usize).collect()
    };
    let (across, down) = (ranges(&info.mi_col_starts), ranges(&info.mi_row_starts));
    columns.resize_with(across.len() * down.len(), Column::default);
    let places = down.iter().flat_map(|rows| across.iter().map(move |columns| (rows, columns)));
    let data = tiles.iter().copied().chain(std::iter::repeat(&[][..]));
    for ((column, (rows, wide)), data) in columns.iter_mut().zip(places).zip(data) {
        column.begin(rows.clone(), wide.clone(), sequence.use_128x128_superblock, &odds);
        column.read(&rules, data);
    }

    // What it leaves.
    let last = columns.get(info.context_update_tile_id as usize);
    let last = last.filter(|_| !header.disable_frame_end_update_cdf);
    let odds = last.and_then(|column| column.odds.clone()).unwrap_or(odds);
    let _ = told.odds.set(Arc::from(odds));
    let _ = told.segments.set(match &header.segmentation {
        of if !of.enabled => None,
        of if !of.update_map => segments,
        _ => {
            let (rows, all) = (header.mi_rows as usize, header.mi_cols as usize);
            let mut map = vec![0; rows * all];
            for column in columns.iter() {
                let lines = map[column.rows.start * all..].chunks_exact_mut(all);
                let own = column.segments.chunks_exact(column.columns.len().max(1));
                for (line, own) in lines.zip(own) {
                    line[column.columns.clone()].copy_from_slice(own);
                }
            }
            Some(Arc::new(map))
        }
    });
    let _ = told.left.set((!header.is_intra()).then(|| {
        let mut left = Left::new(header);
        for column in columns.iter() {
            let (rows, wide) = (column.rows.clone(), column.columns.clone());
            left.note(&column.moves, rows, wide, &rules.before_it);
        }
        left
    }));
    rules
}
