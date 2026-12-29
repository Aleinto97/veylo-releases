//! The contexts of HEVC (9.3): what a bin of each kind is likely to be.

pub(super) const SAO_MERGE: usize = 0;
pub(super) const SAO_TYPE: usize = 1;
pub(super) const SPLIT_CU: usize = 2;
pub(super) const CU_BYPASS: usize = 5;
pub(super) const CU_SKIP: usize = 6;
pub(super) const PRED_MODE: usize = 9;
pub(super) const PART_MODE: usize = 10;
pub(super) const PREV_INTRA_LUMA: usize = 14;
pub(super) const INTRA_CHROMA: usize = 15;
pub(super) const ROOT_CBF: usize = 16;
pub(super) const MERGE_FLAG: usize = 17;
pub(super) const MERGE_IDX: usize = 18;
pub(super) const INTER_PRED: usize = 19;
pub(super) const REF_IDX: usize = 24;
pub(super) const MVP_FLAG: usize = 26;
pub(super) const SPLIT_TRANSFORM: usize = 27;
pub(super) const CBF_LUMA: usize = 30;
pub(super) const CBF_CHROMA: usize = 32;
/// Whether there is any, and whether more than one.
pub(super) const MVD: usize = 37;
pub(super) const CU_QP_DELTA: usize = 39;
/// Luma, then chroma; so are the two of [`RDPCM`] and of [`RDPCM_DIR`].
pub(super) const TRANSFORM_SKIP: usize = 41;
pub(super) const LAST_X_PREFIX: usize = 43;
pub(super) const LAST_Y_PREFIX: usize = 61;
pub(super) const CODED_SUB_BLOCK: usize = 79;
/// 27 of luma and 15 of chroma, and one of each for blocks without a transform.
pub(super) const SIG_COEFF: usize = 83;
pub(super) const GT1: usize = 127;
pub(super) const GT2: usize = 151;
pub(super) const RDPCM: usize = 157;
pub(super) const RDPCM_DIR: usize = 159;
pub(super) const QP_OFFSET: usize = 161;
pub(super) const QP_OFFSET_IDX: usize = 162;
pub(super) const RES_SCALE: usize = 163;
pub(super) const RES_SIGN: usize = 171;
pub(super) const CONTEXTS: usize = 173;
pub(super) type Contexts = [u8; CONTEXTS];

/// Their first values, for each kind of slice (tables 9-5 to 9-37), in the same order.
#[rustfmt::skip]
const INIT: [Contexts; 3] = [
    [
        153, // SAO_MERGE
        200, // SAO_TYPE
        139, 141, 157, // SPLIT_CU
        154, // CU_BYPASS
        154, 154, 154, // CU_SKIP
        154, // PRED_MODE
        184, 154, 139, 154, // PART_MODE
        184, // PREV_INTRA_LUMA
        63, // INTRA_CHROMA
        154, // ROOT_CBF
        154, // MERGE_FLAG
        154, // MERGE_IDX
        154, 154, 154, 154, 154, // INTER_PRED
        154, 154, // REF_IDX
        154, // MVP_FLAG
        153, 138, 138, // SPLIT_TRANSFORM
        111, 141, // CBF_LUMA
        94, 138, 182, 154, 154, // CBF_CHROMA
        154, 154, // MVD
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
        154, 154, // RDPCM
        154, 154, // RDPCM_DIR
        154, // QP_OFFSET
        154, // QP_OFFSET_IDX
        154, 154, 154, 154, 154, 154, 154, 154, // RES_SCALE
        154, 154, // RES_SIGN
    ],
    [
        153, // SAO_MERGE
        185, // SAO_TYPE
        107, 139, 126, // SPLIT_CU
        154, // CU_BYPASS
        197, 185, 201, // CU_SKIP
        149, // PRED_MODE
        154, 139, 154, 154, // PART_MODE
        154, // PREV_INTRA_LUMA
        152, // INTRA_CHROMA
        79, // ROOT_CBF
        110, // MERGE_FLAG
        122, // MERGE_IDX
        95, 79, 63, 31, 31, // INTER_PRED
        153, 153, // REF_IDX
        168, // MVP_FLAG
        124, 138, 94, // SPLIT_TRANSFORM
        153, 111, // CBF_LUMA
        149, 107, 167, 154, 154, // CBF_CHROMA
        140, 198, // MVD
        154, 154, // CU_QP_DELTA
        139, 139, // TRANSFORM_SKIP
        125, 110, 94, 110, 95, 79, 125, 111, 110, 78, 110, 111, 111, 95, 94, 108, 123, 108, // LAST_X_PREFIX
        125, 110, 94, 110, 95, 79, 125, 111, 110, 78, 110, 111, 111, 95, 94, 108, 123, 108, // LAST_Y_PREFIX
        121, 140, 61, 154, // CODED_SUB_BLOCK
        155, 154, 139, 153, 139, 123, 123, 63, 153, 166, 183, 140, 136, 153, 154, 166, 183, 140, // SIG_COEFF
        136, 153, 154, 166, 183, 140, 136, 153, 154, 170, 153, 123, 123, 107, 121, 107, 121, 167,
        151, 183, 140, 151, 183, 140, 140, 140,
        154, 196, 196, 167, 154, 152, 167, 182, 182, 134, 149, 136, 153, 121, 136, 137, 169, 194, // GT1
        166, 167, 154, 167, 137, 182,
        107, 167, 91, 122, 107, 167, // GT2
        139, 139, // RDPCM
        139, 139, // RDPCM_DIR
        154, // QP_OFFSET
        154, // QP_OFFSET_IDX
        154, 154, 154, 154, 154, 154, 154, 154, // RES_SCALE
        154, 154, // RES_SIGN
    ],
    [
        153, // SAO_MERGE
        160, // SAO_TYPE
        107, 139, 126, // SPLIT_CU
        154, // CU_BYPASS
        197, 185, 201, // CU_SKIP
        134, // PRED_MODE
        154, 139, 154, 154, // PART_MODE
        183, // PREV_INTRA_LUMA
        152, // INTRA_CHROMA
        79, // ROOT_CBF
        154, // MERGE_FLAG
        137, // MERGE_IDX
        95, 79, 63, 31, 31, // INTER_PRED
        153, 153, // REF_IDX
        168, // MVP_FLAG
        224, 167, 122, // SPLIT_TRANSFORM
        153, 111, // CBF_LUMA
        149, 92, 167, 154, 154, // CBF_CHROMA
        169, 198, // MVD
        154, 154, // CU_QP_DELTA
        139, 139, // TRANSFORM_SKIP
        125, 110, 124, 110, 95, 94, 125, 111, 111, 79, 125, 126, 111, 111, 79, 108, 123, 93, // LAST_X_PREFIX
        125, 110, 124, 110, 95, 94, 125, 111, 111, 79, 125, 126, 111, 111, 79, 108, 123, 93, // LAST_Y_PREFIX
        121, 140, 61, 154, // CODED_SUB_BLOCK
        170, 154, 139, 153, 139, 123, 123, 63, 124, 166, 183, 140, 136, 153, 154, 166, 183, 140, // SIG_COEFF
        136, 153, 154, 166, 183, 140, 136, 153, 154, 170, 153, 138, 138, 122, 121, 122, 121, 167,
        151, 183, 140, 151, 183, 140, 140, 140,
        154, 196, 167, 167, 154, 152, 167, 182, 182, 134, 149, 136, 153, 121, 136, 122, 169, 208, // GT1
        166, 167, 154, 152, 167, 182,
        107, 167, 91, 107, 107, 167, // GT2
        139, 139, // RDPCM
        139, 139, // RDPCM_DIR
        154, // QP_OFFSET
        154, // QP_OFFSET_IDX
        154, 154, 154, 154, 154, 154, 154, 154, // RES_SCALE
        154, 154, // RES_SIGN
    ],
];

/// The contexts at the start of a slice, a tile or a row that starts anew.
pub(super) fn fresh(kind: usize, slice_qp: i32) -> Contexts {
    INIT[kind].map(|v| {
        let (slope, offset) = (i32::from(v >> 4) * 5 - 45, i32::from(v & 15) * 8 - 16);
        crate::bitstream::cabac::first_state(slope, offset, slice_qp)
    })
}
