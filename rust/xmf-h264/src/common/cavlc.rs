//! Codes of the context-adaptive variable-length coder (CAVLC), clause 9.2 of the specification.
//!
//! The first tables have the codes. The others, for the decoder, are made from them.

/// Bits of a code, and their number. It is 0 for values that do not exist.
pub type Code = (u8, u8);

/// `coeff_token` by context, by number of coefficients and by number of trailing ones.
///
/// See [`coeff_token_context`] for the contexts. The last one is for the DC coefficients of the chroma.
#[rustfmt::skip]
pub static COEFF_TOKENS: [[[Code; 4]; 17]; 5] = [
    [
        [(1, 1), (0, 0), (0, 0), (0, 0)], [(5, 6), (1, 2), (0, 0), (0, 0)], [(7, 8), (4, 6), (1, 3), (0, 0)],
        [(7, 9), (6, 8), (5, 7), (3, 5)], [(7, 10), (6, 9), (5, 8), (3, 6)], [(7, 11), (6, 10), (5, 9), (4, 7)],
        [(15, 13), (6, 11), (5, 10), (4, 8)], [(11, 13), (14, 13), (5, 11), (4, 9)],
        [(8, 13), (10, 13), (13, 13), (4, 10)], [(15, 14), (14, 14), (9, 13), (4, 11)],
        [(11, 14), (10, 14), (13, 14), (12, 13)], [(15, 15), (14, 15), (9, 14), (12, 14)],
        [(11, 15), (10, 15), (13, 15), (8, 14)], [(15, 16), (1, 15), (9, 15), (12, 15)],
        [(11, 16), (14, 16), (13, 16), (8, 15)], [(7, 16), (10, 16), (9, 16), (12, 16)],
        [(4, 16), (6, 16), (5, 16), (8, 16)],
    ],
    [
        [(3, 2), (0, 0), (0, 0), (0, 0)], [(11, 6), (2, 2), (0, 0), (0, 0)], [(7, 6), (7, 5), (3, 3), (0, 0)],
        [(7, 7), (10, 6), (9, 6), (5, 4)], [(7, 8), (6, 6), (5, 6), (4, 4)], [(4, 8), (6, 7), (5, 7), (6, 5)],
        [(7, 9), (6, 8), (5, 8), (8, 6)], [(15, 11), (6, 9), (5, 9), (4, 6)], [(11, 11), (14, 11), (13, 11), (4, 7)],
        [(15, 12), (10, 11), (9, 11), (4, 9)], [(11, 12), (14, 12), (13, 12), (12, 11)],
        [(8, 12), (10, 12), (9, 12), (8, 11)], [(15, 13), (14, 13), (13, 13), (12, 12)],
        [(11, 13), (10, 13), (9, 13), (12, 13)], [(7, 13), (11, 14), (6, 13), (8, 13)],
        [(9, 14), (8, 14), (10, 14), (1, 13)], [(7, 14), (6, 14), (5, 14), (4, 14)],
    ],
    [
        [(15, 4), (0, 0), (0, 0), (0, 0)], [(15, 6), (14, 4), (0, 0), (0, 0)], [(11, 6), (15, 5), (13, 4), (0, 0)],
        [(8, 6), (12, 5), (14, 5), (12, 4)], [(15, 7), (10, 5), (11, 5), (11, 4)],
        [(11, 7), (8, 5), (9, 5), (10, 4)], [(9, 7), (14, 6), (13, 6), (9, 4)], [(8, 7), (10, 6), (9, 6), (8, 4)],
        [(15, 8), (14, 7), (13, 7), (13, 5)], [(11, 8), (14, 8), (10, 7), (12, 6)],
        [(15, 9), (10, 8), (13, 8), (12, 7)], [(11, 9), (14, 9), (9, 8), (12, 8)],
        [(8, 9), (10, 9), (13, 9), (8, 8)], [(13, 10), (7, 9), (9, 9), (12, 9)],
        [(9, 10), (12, 10), (11, 10), (10, 10)], [(5, 10), (8, 10), (7, 10), (6, 10)],
        [(1, 10), (4, 10), (3, 10), (2, 10)],
    ],
    [
        [(3, 6), (0, 0), (0, 0), (0, 0)], [(0, 6), (1, 6), (0, 0), (0, 0)], [(4, 6), (5, 6), (6, 6), (0, 0)],
        [(8, 6), (9, 6), (10, 6), (11, 6)], [(12, 6), (13, 6), (14, 6), (15, 6)],
        [(16, 6), (17, 6), (18, 6), (19, 6)], [(20, 6), (21, 6), (22, 6), (23, 6)],
        [(24, 6), (25, 6), (26, 6), (27, 6)], [(28, 6), (29, 6), (30, 6), (31, 6)],
        [(32, 6), (33, 6), (34, 6), (35, 6)], [(36, 6), (37, 6), (38, 6), (39, 6)],
        [(40, 6), (41, 6), (42, 6), (43, 6)], [(44, 6), (45, 6), (46, 6), (47, 6)],
        [(48, 6), (49, 6), (50, 6), (51, 6)], [(52, 6), (53, 6), (54, 6), (55, 6)],
        [(56, 6), (57, 6), (58, 6), (59, 6)], [(60, 6), (61, 6), (62, 6), (63, 6)],
    ],
    [
        [(1, 2), (0, 0), (0, 0), (0, 0)], [(7, 6), (1, 1), (0, 0), (0, 0)], [(4, 6), (6, 6), (1, 3), (0, 0)],
        [(3, 6), (3, 7), (2, 7), (5, 6)], [(2, 6), (3, 8), (2, 8), (0, 7)], [(0, 0), (0, 0), (0, 0), (0, 0)],
        [(0, 0), (0, 0), (0, 0), (0, 0)], [(0, 0), (0, 0), (0, 0), (0, 0)], [(0, 0), (0, 0), (0, 0), (0, 0)],
        [(0, 0), (0, 0), (0, 0), (0, 0)], [(0, 0), (0, 0), (0, 0), (0, 0)], [(0, 0), (0, 0), (0, 0), (0, 0)],
        [(0, 0), (0, 0), (0, 0), (0, 0)], [(0, 0), (0, 0), (0, 0), (0, 0)], [(0, 0), (0, 0), (0, 0), (0, 0)],
        [(0, 0), (0, 0), (0, 0), (0, 0)], [(0, 0), (0, 0), (0, 0), (0, 0)],
    ],
];

/// `total_zeros` by number of coefficients (from 1 to 15) and by value, for 15 or 16 coefficients.
#[rustfmt::skip]
pub static TOTAL_ZEROS: [[Code; 16]; 16] = [
    [(0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(1, 1), (3, 3), (2, 3), (3, 4), (2, 4), (3, 5), (2, 5), (3, 6), (2, 6), (3, 7), (2, 7), (3, 8), (2, 8), (3, 9), (2, 9), (1, 9)],
    [(7, 3), (6, 3), (5, 3), (4, 3), (3, 3), (5, 4), (4, 4), (3, 4), (2, 4), (3, 5), (2, 5), (3, 6), (2, 6), (1, 6), (0, 6), (0, 0)],
    [(5, 4), (7, 3), (6, 3), (5, 3), (4, 4), (3, 4), (4, 3), (3, 3), (2, 4), (3, 5), (2, 5), (1, 6), (1, 5), (0, 6), (0, 0), (0, 0)],
    [(3, 5), (7, 3), (5, 4), (4, 4), (6, 3), (5, 3), (4, 3), (3, 4), (3, 3), (2, 4), (2, 5), (1, 5), (0, 5), (0, 0), (0, 0), (0, 0)],
    [(5, 4), (4, 4), (3, 4), (7, 3), (6, 3), (5, 3), (4, 3), (3, 3), (2, 4), (1, 5), (1, 4), (0, 5), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(1, 6), (1, 5), (7, 3), (6, 3), (5, 3), (4, 3), (3, 3), (2, 3), (1, 4), (1, 3), (0, 6), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(1, 6), (1, 5), (5, 3), (4, 3), (3, 3), (3, 2), (2, 3), (1, 4), (1, 3), (0, 6), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(1, 6), (1, 4), (1, 5), (3, 3), (3, 2), (2, 2), (2, 3), (1, 3), (0, 6), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(1, 6), (0, 6), (1, 4), (3, 2), (2, 2), (1, 3), (1, 2), (1, 5), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(1, 5), (0, 5), (1, 3), (3, 2), (2, 2), (1, 2), (1, 4), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(0, 4), (1, 4), (1, 3), (2, 3), (1, 1), (3, 3), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(0, 4), (1, 4), (1, 2), (1, 1), (1, 3), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(0, 3), (1, 3), (1, 1), (1, 2), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(0, 2), (1, 2), (1, 1), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(0, 1), (1, 1), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
];

/// The same for the DC coefficients of the chroma, by number of coefficients from 1 to 3.
#[rustfmt::skip]
pub static CHROMA_DC_TOTAL_ZEROS: [[Code; 4]; 4] = [
    [(0, 0), (0, 0), (0, 0), (0, 0)],
    [(1, 1), (1, 2), (1, 3), (0, 3)],
    [(1, 1), (1, 2), (0, 2), (0, 0)],
    [(1, 1), (0, 1), (0, 0), (0, 0)],
];

/// `coeff_token` for the DC coefficients of the chroma in 4:2:2.
#[rustfmt::skip]
pub static TALL_CHROMA_DC_TOKENS: [[Code; 4]; 9] = [
    [(1, 1), (0, 0), (0, 0), (0, 0)], [(15, 7), (1, 2), (0, 0), (0, 0)], [(14, 7), (13, 7), (1, 3), (0, 0)],
    [(7, 9), (12, 7), (11, 7), (1, 5)], [(6, 9), (5, 9), (10, 7), (1, 6)], [(7, 10), (6, 10), (4, 9), (9, 7)],
    [(7, 11), (6, 11), (5, 10), (8, 7)], [(7, 12), (6, 12), (5, 11), (4, 10)], [(7, 13), (5, 12), (4, 12), (4, 11)],
];

/// `total_zeros` for these coefficients, by number of coefficients from 1 to 7.
#[rustfmt::skip]
pub static TALL_CHROMA_DC_TOTAL_ZEROS: [[Code; 8]; 8] = [
    [(0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(1, 1), (2, 3), (3, 3), (2, 4), (3, 4), (1, 4), (1, 5), (0, 5)],
    [(0, 3), (1, 2), (1, 3), (4, 3), (5, 3), (6, 3), (7, 3), (0, 0)],
    [(0, 3), (1, 3), (1, 2), (2, 2), (6, 3), (7, 3), (0, 0), (0, 0)],
    [(6, 3), (0, 2), (1, 2), (2, 2), (7, 3), (0, 0), (0, 0), (0, 0)],
    [(0, 2), (1, 2), (2, 2), (3, 2), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(0, 2), (1, 2), (1, 1), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(0, 1), (1, 1), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
];

/// `run_before` by number of zeros left (7 for those above 6) and by value.
#[rustfmt::skip]
pub static RUNS_BEFORE: [[Code; 15]; 8] = [
    [(0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(1, 1), (0, 1), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(1, 1), (1, 2), (0, 2), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(3, 2), (2, 2), (1, 2), (0, 2), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(3, 2), (2, 2), (1, 2), (1, 3), (0, 3), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(3, 2), (2, 2), (3, 3), (2, 3), (1, 3), (0, 3), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(3, 2), (0, 3), (1, 3), (3, 3), (2, 3), (5, 3), (4, 3), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)],
    [(7, 3), (6, 3), (5, 3), (4, 3), (3, 3), (2, 3), (1, 3), (1, 4), (1, 5), (1, 6), (1, 7), (1, 8), (1, 9), (1, 10), (1, 11)],
];

/// Context for `coeff_token`, by the average number of coefficients of the blocks above and on the left.
#[inline(always)]
pub fn coeff_token_context(average: u8) -> usize {
    match average {
        0 | 1 => 0,
        2 | 3 => 1,
        4..=7 => 2,
        _ => 3,
    }
}

/// Context for the DC coefficients of the chroma.
pub const CHROMA_DC: usize = 4;

/// A value read from the stream, and the number of bits that it takes: 0 if there is no such code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Token {
    pub len: u8,
    pub coefficients: u8,
    pub trailing_ones: u8,
}

const NO_TOKEN: Token = Token {
    len: 0,
    coefficients: 0,
    trailing_ones: 0,
};

/// All the codes of the first three contexts are zeros, a one, and up to three more bits. The position is the number of
/// zeros and the three bits after the one.
static TOKENS: [[Token; 16 * 8]; 3] = {
    let mut tokens = [[NO_TOKEN; 16 * 8]; 3];
    let mut i = 0;
    while i < 3 * 17 * 4 {
        let (context, coefficients, trailing_ones) = (i / 68, i / 4 % 17, i % 4);
        let (code, len) = COEFF_TOKENS[context][coefficients][trailing_ones];
        if len != 0 {
            // The code cannot be zero.
            let zeros = len as u32 - (8 - code.leading_zeros());
            let after = len as u32 - zeros - 1;
            let first = (code as usize ^ (1 << after)) << (3 - after);
            let mut j = 0;
            while j < 1 << (3 - after) {
                tokens[context][zeros as usize * 8 + first + j] = Token {
                    len,
                    coefficients: coefficients as u8,
                    trailing_ones: trailing_ones as u8,
                };
                j += 1;
            }
        }
        i += 1;
    }
    tokens
};

static CHROMA_DC_TOKENS: [Token; 256] = {
    let mut tokens = [NO_TOKEN; 256];
    let mut i = 0;
    while i < 5 * 4 {
        let (coefficients, trailing_ones) = (i / 4, i % 4);
        let (code, len) = COEFF_TOKENS[CHROMA_DC][coefficients][trailing_ones];
        if len != 0 {
            let mut j = 0;
            while j < 1 << (8 - len) {
                tokens[(code as usize) << (8 - len) | j] = Token {
                    len,
                    coefficients: coefficients as u8,
                    trailing_ones: trailing_ones as u8,
                };
                j += 1;
            }
        }
        i += 1;
    }
    tokens
};

/// Finds the code at the start of `bits` in a short table. Returns its index.
fn find(bits: u32, codes: &[Code]) -> Option<usize> {
    codes
        .iter()
        .position(|&(code, len)| len != 0 && bits >> (32 - u32::from(len)) == u32::from(code))
}

/// Reads `coeff_token` for the DC coefficients of the chroma in 4:2:2.
pub fn read_tall_chroma_dc_token(bits: u32) -> Token {
    for (coefficients, codes) in TALL_CHROMA_DC_TOKENS.iter().enumerate() {
        if let Some(trailing_ones) = find(bits, codes) {
            return Token {
                len: codes[trailing_ones].1,
                coefficients: coefficients as u8,
                trailing_ones: trailing_ones as u8,
            };
        }
    }
    NO_TOKEN
}

/// Reads `total_zeros` for 1 to 7 of these coefficients. Returns the value and the length of its code.
pub fn read_tall_chroma_dc_total_zeros(bits: u32, coefficients: u8) -> (u8, u8) {
    let codes = &TALL_CHROMA_DC_TOTAL_ZEROS[usize::from(coefficients & 7)];
    find(bits, codes).map_or((0, 0), |zeros| (zeros as u8, codes[zeros].1))
}

/// Reads `coeff_token` from the next bits of the stream, the first one being the highest.
#[inline(always)]
pub fn read_coeff_token(bits: u32, context: usize) -> Token {
    if context < 3 {
        let zeros = (bits.leading_zeros() as usize).min(15);
        TOKENS[context][zeros * 8 + (bits << zeros << 1 >> 29) as usize]
    } else if context == CHROMA_DC {
        CHROMA_DC_TOKENS[(bits >> 24) as usize]
    } else {
        let code = (bits >> 26) as u8;
        let (coefficients, trailing_ones) = if code == 3 { (0, 0) } else { (code / 4 + 1, code % 4) };
        Token {
            len: if trailing_ones > coefficients { 0 } else { 6 },
            coefficients,
            trailing_ones,
        }
    }
}

/// A value in the high bits, and the length of its code in the low four bits: 0 if there is no such code.
type Entry = u8;

/// Puts a code everywhere it can be in a table with this number of bits.
const fn insert<const N: usize>(mut table: [Entry; N], bits: u32, (code, len): Code, value: usize) -> [Entry; N] {
    if len != 0 {
        let unused = bits - len as u32;
        let mut i = 0;
        while i < 1 << unused {
            table[(code as usize) << unused | i] = (value as u8) << 4 | len;
            i += 1;
        }
    }
    table
}

/// `total_zeros` for one coefficient.
static TOTAL_ZEROS_OF_ONE: [Entry; 512] = {
    let (mut table, mut value) = ([0; 512], 0);
    while value < 16 {
        table = insert(table, 9, TOTAL_ZEROS[1][value], value);
        value += 1;
    }
    table
};

/// `total_zeros` by number of coefficients. The first two are not used.
static TOTAL_ZEROS_OF_MORE: [[Entry; 64]; 16] = {
    let mut tables = [[0; 64]; 16];
    let mut i = 2 * 16;
    while i < 16 * 16 {
        tables[i / 16] = insert(tables[i / 16], 6, TOTAL_ZEROS[i / 16][i % 16], i % 16);
        i += 1;
    }
    tables
};

static CHROMA_DC_TOTAL_ZEROS_OF: [[Entry; 8]; 4] = {
    let mut tables = [[0; 8]; 4];
    let mut i = 4;
    while i < 4 * 4 {
        tables[i / 4] = insert(tables[i / 4], 3, CHROMA_DC_TOTAL_ZEROS[i / 4][i % 4], i % 4);
        i += 1;
    }
    tables
};

/// `run_before` by number of zeros left, up to 6.
static RUNS_OF: [[Entry; 8]; 7] = {
    let mut tables = [[0; 8]; 7];
    let mut i = 15;
    while i < 7 * 15 {
        tables[i / 15] = insert(tables[i / 15], 3, RUNS_BEFORE[i / 15][i % 15], i % 15);
        i += 1;
    }
    tables
};

#[inline(always)]
fn split(entry: Entry) -> (u8, u8) {
    (entry >> 4, entry & 15)
}

/// Reads `total_zeros` for 1 to 15 coefficients. Returns the value and the length of its code, or 0 if there is no such
/// code.
#[inline(always)]
pub fn read_total_zeros(bits: u32, coefficients: u8) -> (u8, u8) {
    split(if coefficients == 1 {
        TOTAL_ZEROS_OF_ONE[(bits >> 23) as usize]
    } else {
        TOTAL_ZEROS_OF_MORE[usize::from(coefficients & 15)][(bits >> 26) as usize]
    })
}

/// The same for the DC coefficients of the chroma, with 1 to 3 coefficients.
#[inline(always)]
pub fn read_chroma_dc_total_zeros(bits: u32, coefficients: u8) -> (u8, u8) {
    split(CHROMA_DC_TOTAL_ZEROS_OF[usize::from(coefficients & 3)][(bits >> 29) as usize])
}

/// Reads `run_before` when there is at least one zero left. Returns the value and the length of its code.
///
/// The value is up to 15 for damaged streams, and can be more than the number of zeros left.
#[inline(always)]
pub fn read_run_before(bits: u32, zeros_left: u8) -> (u8, u8) {
    if zeros_left < 7 {
        split(RUNS_OF[usize::from(zeros_left)][(bits >> 29) as usize])
    } else if bits >> 29 != 0 {
        (7 - (bits >> 29) as u8, 3)
    } else {
        let zeros = (bits.leading_zeros() as u8).min(11);
        (zeros + 4, zeros + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every sequence of bits starts with one code, except a few that start with many zeros.
    #[test]
    fn codes_of_tall_chroma_are_complete() {
        let space = |codes: &[Code]| -> u32 {
            let lens = codes.iter().filter(|(_, len)| *len != 0);
            lens.map(|(_, len)| 1 << (13 - len)).sum()
        };
        let is_ambiguous = |codes: &[Code]| {
            let codes: Vec<_> = codes.iter().filter(|(_, len)| *len != 0).collect();
            codes.iter().enumerate().any(|(i, &&(a, a_len))| {
                let starts_with =
                    |&&(b, b_len): &&Code| b_len >= a_len && u32::from(b) >> (b_len - a_len) == u32::from(a);
                codes.iter().enumerate().any(|(j, b)| i != j && starts_with(b))
            })
        };
        let tokens = TALL_CHROMA_DC_TOKENS.concat();
        assert!(!is_ambiguous(&tokens));
        assert_eq!(space(&tokens), (1 << 13) - 7);
        for codes in &TALL_CHROMA_DC_TOTAL_ZEROS[1..] {
            assert!(!is_ambiguous(codes));
            assert_eq!(space(codes), 1 << 13);
        }
    }

    /// The bits of a code, then ones or zeros.
    fn bits_of((code, len): Code) -> [u32; 2] {
        let bits = u32::from(code) << (32 - u32::from(len));
        [bits, bits | u32::MAX >> len]
    }

    #[test]
    fn all_the_tokens_are_read() {
        for (context, codes) in COEFF_TOKENS.iter().enumerate() {
            let mut fractions = 0.0;
            for (coefficients, codes) in codes.iter().enumerate() {
                for (trailing_ones, &code) in codes.iter().enumerate().filter(|(_, code)| code.1 != 0) {
                    let expected = Token {
                        len: code.1,
                        coefficients: coefficients as u8,
                        trailing_ones: trailing_ones as u8,
                    };
                    for bits in bits_of(code) {
                        assert_eq!(read_coeff_token(bits, context), expected);
                    }
                    fractions += f64::from(code.1).exp2().recip();
                }
            }
            // Some codes do not exist.
            assert!(fractions <= 1.0);
        }
        assert_eq!(read_coeff_token(0, 0).len, 0);
        assert_eq!(read_coeff_token(2 << 26, 3).len, 0);
    }

    #[test]
    fn all_the_zeros_are_read() {
        let check = |codes: &[Code], read: &dyn Fn(u32) -> (u8, u8)| {
            for (value, &code) in codes.iter().enumerate().filter(|(_, code)| code.1 != 0) {
                for bits in bits_of(code) {
                    assert_eq!(read(bits), (value as u8, code.1));
                }
            }
        };
        for count in 1..16 {
            check(&TOTAL_ZEROS[usize::from(count)], &|bits| read_total_zeros(bits, count));
        }
        for count in 1..4 {
            check(&CHROMA_DC_TOTAL_ZEROS[usize::from(count)], &|bits| {
                read_chroma_dc_total_zeros(bits, count)
            });
        }
        for zeros_left in 1..15 {
            check(&RUNS_BEFORE[usize::from(zeros_left.min(7))], &|bits| {
                read_run_before(bits, zeros_left)
            });
        }
        assert_eq!(read_total_zeros(0, 1), (0, 0));
        assert_eq!(read_run_before(0, 14), (15, 12));
    }
}
