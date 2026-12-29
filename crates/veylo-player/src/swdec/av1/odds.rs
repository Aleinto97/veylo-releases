//! How likely each value of each symbol is. All of it follows what comes: every tile begins with what
//! some earlier picture ended with (sections 7.20 and 8.2.6).

use super::tables::*;

/// Of one motion: which of its components are not zero, and each of them ([`One`]).
#[derive(Clone)]
pub(super) struct Moves {
    pub joint: [u16; 4],
    pub sign: [[u16; 2]; 2],
    pub class: [[u16; 16]; 2],
    /// Of the smallest class: the whole sample, its quarters and its eighths.
    pub small: [[u16; 2]; 2],
    pub small_part: [[[u16; 4]; 2]; 2],
    pub small_half: [[u16; 2]; 2],
    /// Of the others.
    pub bits: [[[u16; 2]; 10]; 2],
    pub part: [[u16; 4]; 2],
    pub half: [[u16; 2]; 2],
}
/// Of the coefficients of a transform: by its size, and whether it is of luma or of chroma.
#[derive(Clone)]
pub(super) struct Coefficients {
    /// It has none.
    pub none: [[[u16; 2]; 13]; 5],
    /// How many there are up to the last one, by how many there may be: as a power of two ...
    pub end_16: [[[u16; 8]; 2]; 2],
    pub end_32: [[[u16; 8]; 2]; 2],
    pub end_64: [[[u16; 8]; 2]; 2],
    pub end_128: [[[u16; 8]; 2]; 2],
    pub end_256: [[[u16; 16]; 2]; 2],
    pub end_512: [[u16; 16]; 2],
    pub end_1024: [[u16; 16]; 2],
    /// ... and the upper half of that.
    pub end_more: [[[[u16; 2]; 9]; 2]; 5],
    /// The sign of the first one.
    pub sign: [[[u16; 2]; 3]; 2],
    /// The last one: one, two, or more.
    pub last: [[[[u16; 4]; 4]; 2]; 5],
    /// Any other: nothing, one, two, or more.
    pub base: [[[[u16; 4]; 42]; 2]; 5],
    /// Three steps further, or more.
    pub more: [[[[u16; 4]; 21]; 2]; 5],
}

/// Something with symbols in it.
trait Symbols {
    /// How often each was used counts anew.
    fn begin(&mut self);
}
impl<const N: usize> Symbols for [u16; N] {
    #[inline]
    fn begin(&mut self) {
        self[N - 1] = 0;
    }
}
impl<T: Symbols, const N: usize> Symbols for [T; N] {
    #[inline]
    fn begin(&mut self) {
        self.iter_mut().for_each(T::begin);
    }
}
macro_rules! symbols {
    ($of:ident: $($name:ident)+) => {
        impl Symbols for $of {
            fn begin(&mut self) {
                $(self.$name.begin();)+
            }
        }
    };
}
symbols!(Moves: joint sign class small small_part small_half bits part half);
symbols!(Coefficients: none end_16 end_32 end_64 end_128 end_256 end_512 end_1024 end_more sign
    last base more);

/// All that is not of coefficients, each as the table of its name says.
macro_rules! odds {
    ($($(#[$doc:meta])* $name:ident: $of:ty = $first:expr,)+) => {
        #[derive(Clone)]
        pub(super) struct Odds {
            $($(#[$doc])* pub $name: $of,)+
            /// Of motions, and of those within one picture.
            pub moves: [Moves; 2],
            pub coefficients: Coefficients,
        }
        impl Odds {
            /// Those every stream begins with. `quantiser`: of the picture.
            pub fn first(quantiser: u8) -> Box<Self> {
                Box::new(Self {
                    $($name: $first,)+
                    moves: [MOVES.clone(), MOVES.clone()],
                    coefficients: Self::first_coefficients(quantiser).clone(),
                })
            }
            /// How often each was used counts anew.
            pub fn begin(&mut self) {
                $(self.$name.begin();)+
                self.moves.iter_mut().for_each(Moves::begin);
                self.coefficients.begin();
            }
        }
    };
}
odds! {
    key_mode: [[[u16; 16]; 5]; 5] = KEY_MODE,
    mode: [[u16; 16]; 4] = MODE,
    chroma_mode: [[[u16; 16]; 13]; 2] = CHROMA_MODE,
    angle: [[u16; 8]; 8] = ANGLE,
    copied: [u16; 2] = COPIED,
    partition_8: [[u16; 4]; 4] = PARTITION_8,
    partition: [[[u16; 16]; 4]; 3] = PARTITION,
    partition_128: [[u16; 8]; 4] = PARTITION_128,
    tx_8: [[u16; 2]; 3] = TX_8,
    tx: [[[u16; 4]; 3]; 3] = TX,
    split: [[u16; 2]; 21] = SPLIT,
    filter_mode: [u16; 8] = FILTER_MODE,
    filtered: [[u16; 2]; 22] = FILTERED,
    segment: [[u16; 8]; 3] = SEGMENT,
    as_before: [[u16; 2]; 3] = AS_BEFORE,
    new_move: [[u16; 2]; 6] = NEW_MOVE,
    no_move: [[u16; 2]; 2] = NO_MOVE,
    near_move: [[u16; 2]; 6] = NEAR_MOVE,
    further: [[u16; 2]; 3] = FURTHER,
    inter: [[u16; 2]; 4] = INTER,
    both: [[u16; 2]; 5] = BOTH,
    skip_mode: [[u16; 2]; 3] = SKIP_MODE,
    skip: [[u16; 2]; 3] = SKIP,
    forward: [[[u16; 2]; 3]; 3] = FORWARD,
    backward: [[[u16; 2]; 2]; 3] = BACKWARD,
    single: [[[u16; 2]; 6]; 3] = SINGLE,
    one_way: [[u16; 2]; 5] = ONE_WAY,
    same_side: [[[u16; 2]; 3]; 3] = SAME_SIDE,
    both_modes: [[u16; 8]; 8] = BOTH_MODES,
    between: [[u16; 4]; 16] = BETWEEN,
    motion: [[u16; 4]; 22] = MOTION,
    overlap: [[u16; 2]; 22] = OVERLAP,
    distance: [[u16; 2]; 6] = DISTANCE,
    masked: [[u16; 2]; 6] = MASKED,
    mask: [[u16; 2]; 22] = MASK,
    mixed: [[u16; 2]; 3] = MIXED,
    mixed_mode: [[u16; 4]; 3] = MIXED_MODE,
    wedge: [[u16; 16]; 22] = WEDGE,
    mixed_wedge: [[u16; 2]; 22] = MIXED_WEDGE,
    palette_size: [[u16; 8]; 7] = PALETTE_SIZE,
    palette_size_chroma: [[u16; 8]; 7] = PALETTE_SIZE_CHROMA,
    palette: [[[u16; 2]; 3]; 7] = PALETTE,
    palette_chroma: [[u16; 2]; 2] = PALETTE_CHROMA,
    color: [[[u16; 8]; 5]; 7] = COLOR,
    color_chroma: [[[u16; 8]; 5]; 7] = COLOR_CHROMA,
    less_fine: [u16; 4] = LESS_FINE,
    /// For all edges, or for those of one kind.
    less_smooth: [[u16; 4]; 5] = [LESS_SMOOTH; 5],
    kind_intra_1: [[[u16; 8]; 13]; 2] = KIND_INTRA_1,
    kind_intra_2: [[[u16; 8]; 13]; 3] = KIND_INTRA_2,
    kind_inter_1: [[u16; 16]; 2] = KIND_INTER_1,
    kind_inter_2: [u16; 16] = KIND_INTER_2,
    kind_inter_3: [[u16; 2]; 4] = KIND_INTER_3,
    luma_signs: [u16; 8] = LUMA_SIGNS,
    luma_share: [[u16; 16]; 6] = LUMA_SHARE,
    wiener: [u16; 2] = WIENER,
    guided: [u16; 2] = GUIDED,
    restored: [u16; 4] = RESTORED,
}
impl Odds {
    /// Of coefficients they go by the quantiser of the picture.
    fn first_coefficients(quantiser: u8) -> &'static Coefficients {
        &COEFFICIENTS[match quantiser {
            0..=20 => 0,
            21..=60 => 1,
            61..=120 => 2,
            _ => 3,
        }]
    }
}
