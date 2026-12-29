//! Checks that the functions for separate rows give the same bytes as those for whole images.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

use xmf_color::{
    bgra_row_to_luma, bgra_rows_to_chroma, bgra_to_yuv420, ConvertError, Plane, PlaneMut, PlaneName, Size, Yuv420Mut,
};

fn noise(len: usize) -> Vec<u8> {
    let mut state = 1u32;
    let mut next = || {
        state = state.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
        state.to_le_bytes()[3]
    };
    (0..len).map(|_| next()).collect()
}

#[test]
fn rows_match_the_whole_frame() {
    for (width, height) in [(1usize, 1usize), (2, 3), (33, 4), (46, 5), (101, 2)] {
        let (stride, chroma) = (width * 4, (width.div_ceil(2), height.div_ceil(2)));
        let bgra = noise(stride * height);
        let mut y = vec![0; width * height];
        let [mut u, mut v] = [(); 2].map(|()| vec![0; chroma.0 * chroma.1]);
        let mut frame = Yuv420Mut {
            y: PlaneMut {
                data: &mut y,
                stride: width,
            },
            u: PlaneMut {
                data: &mut u,
                stride: chroma.0,
            },
            v: PlaneMut {
                data: &mut v,
                stride: chroma.0,
            },
        };
        let src = Plane { data: &bgra, stride };
        bgra_to_yuv420(src, &mut frame, Size { width, height }).expect("valid planes");

        for (bgra, expected) in bgra.chunks_exact(stride).zip(y.chunks_exact(width)) {
            let mut luma = vec![0; width];
            bgra_row_to_luma(bgra, &mut luma).expect("valid rows");
            assert_eq!(luma, expected, "{width}x{height}");
        }
        let expected = u.chunks_exact(chroma.0).zip(v.chunks_exact(chroma.0));
        for (rows, expected) in bgra.chunks(stride * 2).zip(expected) {
            let (top, bottom) = rows.split_at(stride);
            // Longer rows are accepted.
            let [mut u, mut v] = [(); 2].map(|()| vec![7; chroma.0 + 1]);
            bgra_rows_to_chroma(top, bottom, &mut u, &mut v).expect("valid rows");
            assert_eq!((&u[..chroma.0], &v[..chroma.0]), expected, "{width}x{height}");
            assert_eq!((u[chroma.0], v[chroma.0]), (7, 7));
        }
    }
}

#[test]
fn short_rows_are_refused() {
    let refused = |plane, len, required| Err(ConvertError::BufferTooSmall { plane, len, required });
    let (bgra, mut u, mut v) = ([0; 12], [9; 2], [9; 2]);
    assert_eq!(
        bgra_row_to_luma(&bgra[..11], &mut [9; 3]),
        refused(PlaneName::Bgra, 11, 12)
    );
    assert_eq!(
        bgra_rows_to_chroma(&bgra, &bgra[..8], &mut u, &mut v),
        refused(PlaneName::Bgra, 8, 12)
    );
    assert_eq!(
        bgra_rows_to_chroma(&bgra, &bgra, &mut u[..1], &mut v),
        refused(PlaneName::U, 1, 2)
    );
    assert_eq!(
        bgra_rows_to_chroma(&bgra, &[], &mut u, &mut v[..1]),
        refused(PlaneName::V, 1, 2)
    );
    assert_eq!((u, v), ([9; 2], [9; 2]));
}
