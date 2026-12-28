//! The contexts an I slice of HEVC uses (9.3).

pub(super) const SAO_MERGE: usize = 0;
pub(super) const SAO_TYPE: usize = 1;
pub(super) const SPLIT_CU: usize = 2;
pub(super) const CU_TQ_BYPASS: usize = 5;
pub(super) const PART_MODE: usize = 6;
pub(super) const PREV_INTRA_LUMA: usize = 7;
pub(super) const INTRA_CHROMA: usize = 8;
pub(super) const SPLIT_TRANSFORM: usize = 9;
pub(super) const CBF_LUMA: usize = 12;
pub(super) const CBF_CHROMA: usize = 14;
pub(super) const CU_QP_DELTA: usize = 19;
pub(super) const TRANSFORM_SKIP: usize = 21;
pub(super) const LAST_X_PREFIX: usize = 23;
pub(super) const LAST_Y_PREFIX: usize = 41;
pub(super) const CODED_SUB_BLOCK: usize = 59;
pub(super) const SIG_COEFF: usize = 63;
pub(super) const GT1: usize = 107;
pub(super) const GT2: usize = 131;
pub(super) const CONTEXTS: usize = 137;
pub(super) type Contexts = [u8; CONTEXTS];

/// Their first values (initType 0), in the same order.
#[rustfmt::skip]
const INIT: [u8; CONTEXTS] = [
    153, // SAO_MERGE
    200, // SAO_TYPE
    139, 141, 157, // SPLIT_CU
    154, // CU_TQ_BYPASS
    184, // PART_MODE
    184, // PREV_INTRA_LUMA
    63, // INTRA_CHROMA
    153, 138, 138, // SPLIT_TRANSFORM
    111, 141, // CBF_LUMA
    94, 138, 182, 154, 154, // CBF_CHROMA
    154, 154, // CU_QP_DELTA
    139, 139, // TRANSFORM_SKIP
    110, 110, 124, 125, 140, 153, 125, 127, 140, 109, 111, 143, 127, 111, 79, 108, 123, 63, // LAST_X_PREFIX
    110, 110, 124, 125, 140, 153, 125, 127, 140, 109, 111, 143, 127, 111, 79, 108, 123, 63, // LAST_Y_PREFIX
    91, 171, 134, 141, // CODED_SUB_BLOCK
    111, 111, 125, 110, 110, 94, 124, 108, 124, 107, 125, 141, 179, 153, 125, 107, 125, 141, // SIG_COEFF
    179, 153, 125, 107, 125, 141, 179, 153, 125, 140, 139, 182, 182, 152, 136, 152, 136, 153,
    136, 139, 111, 136, 139, 111, 141, 111,
    140, 92, 137, 138, 140, 152, 138, 139, 153, 74, 149, 92, 139, 107, 122, 152, 140, 179, // GT1
    166, 182, 140, 227, 122, 197,
    138, 153, 136, 167, 152, 152, // GT2
];

/// The contexts at the start of a slice, a tile or a row that starts anew.
pub(super) fn fresh(slice_qp: i32) -> Contexts {
    INIT.map(|v| {
        let (slope, offset) = (i32::from(v >> 4) * 5 - 45, i32::from(v & 15) * 8 - 16);
        crate::bitstream::cabac::first_state(slope, offset, slice_qp)
    })
}
