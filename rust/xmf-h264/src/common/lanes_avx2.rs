//! Vectors of 32 bytes. Each half has its own block or its own rows.

use xmf_vp9_avx2::I16x16;

/// The eight samples from `at`.
#[inline(always)]
pub fn eight(samples: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(samples[at..at + 8].try_into().expect("the slice has this length"))
}

/// The 16 samples from `at`.
#[inline(always)]
pub fn sixteen(samples: &[u8], at: usize) -> &[u8; 16] {
    samples[at..at + 16].try_into().expect("the slice has this length")
}

/// Swaps the rows and the columns of the two 4x4 blocks of each half. The first vector has the columns 0 and 1 of the
/// first block, the second one its columns 2 and 3, and the others those of the last block.
#[inline(always)]
pub fn swap_4x4([a, b, c, d]: [I16x16; 4]) -> [I16x16; 4] {
    let (ab, cd) = (a.unpack_low(b), c.unpack_low(d));
    let (last_ab, last_cd) = (a.unpack_high(b), c.unpack_high(d));
    [
        ab.unpack_low_pairs(cd),
        ab.unpack_high_pairs(cd),
        last_ab.unpack_low_pairs(last_cd),
        last_ab.unpack_high_pairs(last_cd),
    ]
}

/// From the result of [`swap_4x4`], one column of both blocks in each vector.
#[inline(always)]
pub fn join_columns([a, b, c, d]: [I16x16; 4]) -> [I16x16; 4] {
    [
        a.first_quarters(c),
        a.last_quarters(c),
        b.first_quarters(d),
        b.last_quarters(d),
    ]
}
