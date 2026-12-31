//! What is done on several pixels at a time.

use wide::{i32x8, u8x16, CmpEq};

#[inline(always)]
pub(super) fn load(pixels: &[u32]) -> u8x16 {
    let pixels: [u32; 4] = pixels[..4].try_into().expect("this has 4 pixels");
    bytemuck::cast(pixels)
}

/// Returns a bit for each of eight counts, which is set if the count is not zero.
#[inline(always)]
pub(super) fn used_mask(counts: &[u32]) -> u32 {
    let counts: [u32; 8] = counts[..8].try_into().expect("this has 8 counts");
    let unused = bytemuck::cast::<_, i32x8>(counts).cmp_eq(i32x8::ZERO);
    !unused.move_mask() as u32 & 0xff
}

/// Returns a bit for each of eight counts, which is set if the next count is not the same.
#[inline(always)]
pub(super) fn change_mask(counts: &[u32]) -> u32 {
    let load = |counts: &[u32]| {
        let counts: [u32; 8] = counts[..8].try_into().expect("this has 8 counts");
        bytemuck::cast::<_, i32x8>(counts)
    };
    !load(counts).cmp_eq(load(&counts[1..])).move_mask() as u32 & 0xff
}

/// Number of pixels that are the same at the beginning of `a` and `b`, at most `max_len`.
#[inline]
pub(super) fn matching_len(a: &[u32], b: &[u32], max_len: usize) -> usize {
    let (a, b) = (&a[..max_len], &b[..max_len]);
    let mut len = 0;
    for (a, b) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        let equal = load(a).cmp_eq(load(b)).move_mask() as u32;
        if equal != 0xffff {
            return len + (equal.trailing_ones() / 4) as usize;
        }
        len += 4;
    }
    len + a[len..].iter().zip(&b[len..]).take_while(|(a, b)| a == b).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_end_at_the_first_difference() {
        let a: Vec<u32> = (0..40).map(|i| i * 0x0101_0101).collect();
        for max_len in 0..a.len() {
            for different in 0..a.len() {
                let mut b = a.clone();
                b[different] ^= 1 << (different % 32);
                assert_eq!(matching_len(&a, &b, max_len), different.min(max_len));
            }
        }
    }
}
