//! Sizes of blocks and of transforms, each by its number in the standard (its sections 6.10.4, 6.10.16
//! and 9.3).

/// No block has it.
pub(super) const NO_SIZE: u8 = 255;
/// Numbers of blocks that are asked for by name.
pub(super) const BLOCK_4: u8 = 0;
pub(super) const BLOCK_8: u8 = 3;
pub(super) const BLOCK_32: u8 = 9;
pub(super) const BLOCK_64: u8 = 12;
pub(super) const BLOCK_128: u8 = 15;
/// And of transforms.
pub(super) const TX_4: u8 = 0;
pub(super) const TX_8: u8 = 1;
pub(super) const TX_16: u8 = 2;
pub(super) const TX_32: u8 = 3;
pub(super) const TX_64: u8 = 4;
pub(super) const TX_16_32: u8 = 9;
pub(super) const TX_32_16: u8 = 10;
pub(super) const TX_16_64: u8 = 17;
pub(super) const TX_64_16: u8 = 18;

/// Blocks of 4 x 4 across a block.
#[rustfmt::skip]
pub(super) static WIDE: [u8; 22] =
    [1, 1, 2, 2, 2, 4, 4, 4, 8, 8, 8, 16, 16, 16, 32, 32, 1, 4, 2, 8, 4, 16];

/// And down.
#[rustfmt::skip]
pub(super) static HIGH: [u8; 22] =
    [1, 2, 1, 2, 4, 2, 4, 8, 4, 8, 16, 8, 16, 32, 16, 32, 4, 1, 8, 2, 16, 4];

/// Sizes that share the odds of their modes.
#[rustfmt::skip]
pub(super) static GROUP: [u8; 22] =
    [0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 3, 3, 3, 3, 0, 0, 1, 1, 2, 2];

/// The largest transform of a block.
#[rustfmt::skip]
pub(super) static LARGEST_TX: [u8; 22] =
    [0, 5, 6, 1, 7, 8, 2, 9, 10, 3, 11, 12, 4, 4, 4, 4, 13, 14, 15, 16, 17, 18];

/// How often that can be halved until it is one of 4 x 4.
#[rustfmt::skip]
pub(super) static TX_STEPS: [u8; 22] =
    [0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4, 4, 4, 4, 2, 2, 3, 3, 4, 4];

/// The size of the parts of a square block, by how it is divided.
#[rustfmt::skip]
pub(super) static PARTS: [[u8; 22]; 10] =
    [[0, 255, 255, 3, 255, 255, 6, 255, 255, 9, 255, 255, 12, 255, 255, 15, 255, 255, 255, 255,
    255, 255], [255, 255, 255, 2, 255, 255, 5, 255, 255, 8, 255, 255, 11, 255, 255, 14, 255, 255,
    255, 255, 255, 255], [255, 255, 255, 1, 255, 255, 4, 255, 255, 7, 255, 255, 10, 255, 255, 13,
    255, 255, 255, 255, 255, 255], [255, 255, 255, 0, 255, 255, 3, 255, 255, 6, 255, 255, 9, 255,
    255, 12, 255, 255, 255, 255, 255, 255], [255, 255, 255, 2, 255, 255, 5, 255, 255, 8, 255, 255,
    11, 255, 255, 14, 255, 255, 255, 255, 255, 255], [255, 255, 255, 2, 255, 255, 5, 255, 255, 8,
    255, 255, 11, 255, 255, 14, 255, 255, 255, 255, 255, 255], [255, 255, 255, 1, 255, 255, 4, 255,
    255, 7, 255, 255, 10, 255, 255, 13, 255, 255, 255, 255, 255, 255], [255, 255, 255, 1, 255, 255,
    4, 255, 255, 7, 255, 255, 10, 255, 255, 13, 255, 255, 255, 255, 255, 255], [255, 255, 255, 255,
    255, 255, 17, 255, 255, 19, 255, 255, 21, 255, 255, 255, 255, 255, 255, 255, 255, 255], [255,
    255, 255, 255, 255, 255, 16, 255, 255, 18, 255, 255, 20, 255, 255, 255, 255, 255, 255, 255,
    255, 255]];

/// The size of a block in a plane that is halved across, and down.
#[rustfmt::skip]
pub(super) static CHROMA: [[[u8; 2]; 2]; 22] =
    [[[0, 0], [0, 0]], [[1, 0], [255, 0]], [[2, 255], [0, 0]], [[3, 2], [1, 0]], [[4, 3], [255,
    1]], [[5, 255], [3, 2]], [[6, 5], [4, 3]], [[7, 6], [255, 4]], [[8, 255], [6, 5]], [[9, 8], [7,
    6]], [[10, 9], [255, 7]], [[11, 255], [9, 8]], [[12, 11], [10, 9]], [[13, 12], [255, 10]],
    [[14, 255], [12, 11]], [[15, 14], [13, 12]], [[16, 1], [255, 1]], [[17, 255], [2, 2]], [[18,
    4], [255, 16]], [[19, 255], [5, 17]], [[20, 7], [255, 18]], [[21, 255], [8, 19]]];

/// Blocks of 4 x 4 across a transform.
#[rustfmt::skip]
pub(super) static TX_WIDE: [u8; 19] =
    [1, 2, 4, 8, 16, 1, 2, 2, 4, 4, 8, 8, 16, 1, 4, 2, 8, 4, 16];

/// And down.
#[rustfmt::skip]
pub(super) static TX_HIGH: [u8; 19] =
    [1, 2, 4, 8, 16, 2, 1, 4, 2, 8, 4, 16, 8, 4, 1, 8, 2, 16, 4];

/// The next smaller transform.
#[rustfmt::skip]
pub(super) static TX_HALF: [u8; 19] =
    [0, 0, 1, 2, 3, 0, 0, 1, 1, 2, 2, 3, 3, 5, 6, 7, 8, 9, 10];

/// The square one of its shorter side.
#[rustfmt::skip]
pub(super) static TX_LEAST: [u8; 19] =
    [0, 1, 2, 3, 4, 0, 0, 1, 1, 2, 2, 3, 3, 0, 0, 1, 1, 2, 2];

/// And of the longer.
#[rustfmt::skip]
pub(super) static TX_MOST: [u8; 19] =
    [0, 1, 2, 3, 4, 1, 1, 2, 2, 3, 3, 4, 4, 2, 2, 3, 3, 4, 4];
