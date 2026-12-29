//! Checks that the functions for separate rows give the same bytes as those for whole images.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

use xmf_xpp::rows::{bgra_to_chroma, bgra_to_luma, compare32_rows, compare8_rows, ycocg420_to_bgra_row};
use xmf_xpp::{Plane, PlaneError, PlaneMut, PlaneName, Rect, Size};

const SIZE: Size = Size { width: 46, height: 10 };
const ROW_LEN: usize = SIZE.width * 4;

fn noise(len: usize) -> Vec<u8> {
    let mut state = 1u32;
    let mut next = || {
        state = state.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
        state.to_le_bytes()[3]
    };
    (0..len).map(|_| next()).collect()
}

/// Splits an image into rows that are not in one buffer.
fn rows(image: &[u8], len: usize) -> Vec<Vec<u8>> {
    image.chunks_exact(len).map(<[u8]>::to_vec).collect()
}

#[test]
fn ycocg420_matches() {
    let bgra = noise(ROW_LEN * SIZE.height);
    let chroma_width = SIZE.width / 2;
    let (width, step) = (SIZE.width, |len: usize| isize::try_from(len).expect("small"));
    let mut planes = [
        vec![0; width * SIZE.height],
        vec![0; chroma_width * SIZE.height / 2],
        vec![0; chroma_width * SIZE.height / 2],
    ];
    let [y, co, cg] = &mut planes;
    let mut dst = [
        PlaneMut::new(y, step(width)),
        PlaneMut::new(co, step(chroma_width)),
        PlaneMut::new(cg, step(chroma_width)),
    ];
    xmf_xpp::bgra_to_ycocg420(Plane::new(&bgra, step(ROW_LEN)), &mut dst, SIZE).expect("valid planes");
    let mut decoded = vec![0; bgra.len()];
    let [y, co, cg] = &planes;
    let src = [
        Plane::new(y, step(width)),
        Plane::new(co, step(chroma_width)),
        Plane::new(cg, step(chroma_width)),
    ];
    xmf_xpp::ycocg420_to_bgra(src, &mut PlaneMut::new(&mut decoded, step(ROW_LEN)), SIZE).expect("valid planes");

    let (bgra, decoded) = (rows(&bgra, ROW_LEN), rows(&decoded, ROW_LEN));
    let [y, co, cg] = [(y, width), (co, chroma_width), (cg, chroma_width)].map(|(plane, len)| rows(plane, len));
    for row in 0..SIZE.height {
        let mut luma = vec![0; width];
        bgra_to_luma(&bgra[row], &mut luma).expect("valid rows");
        assert_eq!(luma, y[row]);

        let mut image = vec![0; ROW_LEN];
        ycocg420_to_bgra_row(&y[row], &co[row / 2], &cg[row / 2], &mut image).expect("valid rows");
        assert_eq!(image, decoded[row]);
    }
    for (row, pair) in bgra.chunks_exact(2).enumerate() {
        let mut chroma = [vec![0; chroma_width], vec![0; chroma_width]];
        let [first, second] = &mut chroma;
        bgra_to_chroma(&pair[0], &pair[1], first, second).expect("valid rows");
        assert_eq!(chroma, [co[row].clone(), cg[row].clone()]);
    }
}

#[test]
fn short_rows_are_refused() {
    let refused = |plane, len| Err(PlaneError::OutOfBounds { plane, len });
    let (long, short) = ([0; 16], [0; 15]);
    let mut luma = [9; 4];
    assert_eq!(bgra_to_luma(&short, &mut luma), refused(PlaneName::Source, 15));
    assert_eq!(luma, [9; 4]);

    let (mut co, mut cg) = ([9; 2], [9; 2]);
    for (top, bottom) in [(&long[..], &short[..]), (&short, &long)] {
        assert_eq!(
            bgra_to_chroma(top, bottom, &mut co, &mut cg),
            refused(PlaneName::Source, 15)
        );
    }
    assert_eq!(
        bgra_to_chroma(&long, &long, &mut co, &mut cg[..1]),
        refused(PlaneName::Cg, 1)
    );
    assert_eq!((co, cg), ([9; 2], [9; 2]));

    let mut bgra = [9; 16];
    let image = &mut bgra;
    assert_eq!(ycocg420_to_bgra_row(&[0; 3], &co, &cg, image), refused(PlaneName::Y, 3));
    assert_eq!(
        ycocg420_to_bgra_row(&luma, &co, &cg[..1], image),
        refused(PlaneName::Cg, 1)
    );
    assert_eq!(
        ycocg420_to_bgra_row(&luma, &co, &cg, &mut image[..15]),
        refused(PlaneName::Destination, 15)
    );
    assert_eq!(bgra, [9; 16]);
}

#[test]
fn comparisons_match() {
    let first = noise(ROW_LEN * SIZE.height);
    let mut second = first.clone();
    let step = isize::try_from(ROW_LEN).expect("small");
    for changes in 0..4 {
        let whole = [&first, &second].map(|image| Plane::new(image, step));
        let separate = [&first, &second].map(|image| rows(image, ROW_LEN));
        let row = |y: usize| [&separate[0][y][..], &separate[1][y][..]];
        let bytes = Size { width: ROW_LEN, ..SIZE };
        let [a, b] = whole;
        assert_eq!(Ok(compare32_rows(SIZE, row)), xmf_xpp::compare32(a, b, SIZE));
        assert_eq!(Ok(compare8_rows(bytes, row)), xmf_xpp::compare8(a, b, bytes));
        second[(changes * 613 + 500) % first.len()] ^= 1;
    }
}

/// Rows of the wrong length give a wrong result at worst.
#[test]
fn comparisons_accept_any_row() {
    let (zeros, ones) = ([0; 200], [1; 200]);
    let size = Size { width: 50, height: 3 };
    let missing = |y: usize| [&zeros[..[200, 0, 90][y]], &ones[..[0, 200, 100][y]]];
    let expected = Rect {
        x: 0,
        y: 0,
        width: 32,
        height: 3,
    };
    assert_eq!(compare32_rows(size, missing), Some(expected));
    assert_eq!(compare32_rows(size, |_| [&[], &ones]), None);
    let shrinking = |y: usize| [&zeros[..200 - 60 * y], &ones[..200 - 60 * y]];
    assert!(compare8_rows(size, shrinking).is_some());
}

/// There is no row to read in an empty image.
#[test]
fn empty_images_are_equal() {
    for (width, height) in [(0, 0), (0, usize::MAX), (usize::MAX, 0)] {
        let size = Size { width, height };
        assert_eq!(compare32_rows(size, |_| unreachable!("no row")), None);
        assert_eq!(compare8_rows(size, |_| unreachable!("no row")), None);
    }
}
