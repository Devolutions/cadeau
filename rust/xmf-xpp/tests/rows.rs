//! Checks that the functions for separate rows give the same bytes as those for whole images.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

use core::cell::RefCell;

use xmf_xpp::rows::{
    a710_to_bgra_row, bgra_to_a710_row, bgra_to_chroma, bgra_to_luma, bgra_to_ycocg_row, compare32_rows,
    compare32_tiles, compare8_rows, multiply_alpha_row, multiply_alpha_row_in_place, unmultiply_alpha_row,
    unmultiply_alpha_row_in_place, ycocg420_to_bgra_row, ycocg_to_bgra_row, Tiles,
};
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

fn refs<T>([first, second, third]: &[T; 3]) -> [&T; 3] {
    [first, second, third]
}

fn muts<T>([first, second, third]: &mut [T; 3]) -> [&mut T; 3] {
    [first, second, third]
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

/// The tiles are given at most once, never outside of the image, and all of them if nothing differs.
#[test]
fn comparisons_of_tiles_match() {
    for (width, height) in [(1, 5), (16, 16), (17, 20), (63, 3), (64, 33), (200, 50), (1000, 18)] {
        let size = Size { width, height };
        let row_len = width * 4;
        let (columns, tile_rows) = (width.div_ceil(16), height.div_ceil(16));
        let first = noise(row_len * height);
        let mut second = first.clone();
        for changes in 0..6 {
            let rows = |y: usize| [&first[y * row_len..][..row_len], &second[y * row_len..][..row_len]];
            let seen = RefCell::new(vec![0; columns * tile_rows]);
            let find = |tiles: Tiles| {
                assert!(!tiles.columns.is_empty() && tiles.columns.end <= columns, "{tiles:?}");
                assert_eq!(tiles.rows.start % 16, 0);
                assert_eq!(tiles.rows.end, height.min(tiles.rows.start + 16));
                let differs = |column: &usize| {
                    tiles.rows.clone().any(|y| {
                        let [first, second] = rows(y).map(|row| &row[column * 64..row_len.min(column * 64 + 64)]);
                        first != second
                    })
                };
                for column in tiles.columns.clone() {
                    seen.borrow_mut()[tiles.rows.start / 16 * columns + column] += 1;
                }
                Some((
                    tiles.columns.clone().find(differs)?,
                    tiles.columns.clone().rfind(differs)?,
                ))
            };
            let result = compare32_tiles(size, find);
            assert_eq!(
                result,
                compare32_rows(size, rows),
                "{width}x{height}, {changes} changes"
            );
            assert_eq!(result.is_none(), changes == 0);
            let seen = seen.into_inner();
            assert!(seen.iter().all(|count| *count <= 1), "{width}x{height}: {seen:?}");
            assert!(
                changes > 0 || seen.iter().all(|count| *count == 1),
                "{width}x{height}: {seen:?}"
            );

            let position = (changes + 1) * 7919 % second.len();
            second[position] = !first[position];
        }
    }
}

/// Short rows have their own code. The result must be the same as with one more tile that never changes.
#[test]
fn comparisons_of_short_rows_match() {
    for width in 1..=20 {
        for height in 1..=12 {
            let first = noise(width * height);
            for changed in (0..width * height).step_by(5) {
                for other in [changed, width * height - 1, changed / 2] {
                    let mut second = first.clone();
                    second[changed] = !first[changed];
                    second[other] = !first[other];
                    let row = |y: usize| [&first[y * width..][..width], &second[y * width..][..width]];
                    let position = |index: usize| (index % width / 4, index / width / 4);
                    let ((x0, y0), (x1, y1)) = (position(changed), position(other));
                    let expected = Rect {
                        x: x0.min(x1) * 4,
                        y: y0.min(y1) * 4,
                        width: (x0.abs_diff(x1) + 1) * 4,
                        height: (y0.abs_diff(y1) + 1) * 4,
                    };
                    let size = Size { width, height };
                    assert_eq!(compare8_rows(size, row), Some(expected), "{size:?} {changed} {other}");
                }
            }
        }
    }
}

/// Rows of the wrong length give a wrong result at worst.
#[test]
fn comparisons_accept_any_row() {
    let (zeros, ones) = ([0; 200], [1; 200]);
    let size = Size { width: 50, height: 3 };
    let missing = |y: usize| [&zeros[..[200, 0, 90][y]], &ones[..[0, 200, 100][y]]];
    let found = compare32_rows(size, missing).expect("the first row differs");
    assert!(
        found.x + found.width <= size.width && found.y + found.height <= size.height,
        "{found:?}"
    );
    assert_eq!(compare32_rows(size, |_| [&[], &ones]), None);
    let shrinking = |y: usize| [&zeros[..200 - 60 * y], &ones[..200 - 60 * y]];
    assert!(compare8_rows(size, shrinking).is_some());
}

/// The functions for one row do the same as those for an image, and refuse rows that are too short.
#[test]
fn rows_of_three_planes_match() {
    type Split = fn(&[u8], [&mut [i16]; 3]) -> Result<(), PlaneError>;
    type Join = fn([&[i16]; 3], &mut [u8]) -> Result<(), PlaneError>;
    type SplitImage = fn(Plane<'_, u8>, &mut [PlaneMut<'_, i16>; 3], Size) -> Result<(), PlaneError>;
    type JoinImage = fn([Plane<'_, i16>; 3], &mut PlaneMut<'_, u8>, Size) -> Result<(), PlaneError>;
    let formats: [(Split, SplitImage, Join, JoinImage); 2] = [
        (
            bgra_to_a710_row,
            xmf_xpp::bgra_to_a710,
            a710_to_bgra_row,
            xmf_xpp::a710_to_bgra,
        ),
        (
            bgra_to_ycocg_row,
            xmf_xpp::bgra_to_ycocg,
            ycocg_to_bgra_row,
            xmf_xpp::ycocg_to_bgra,
        ),
    ];
    for (split_row, split, join_row, join) in formats {
        for width in 1..70 {
            let size = Size { width, height: 1 };
            let bgra = noise(width * 4);

            let mut planes = [(); 3].map(|()| vec![0; width]);
            split_row(&bgra, muts(&mut planes).map(Vec::as_mut_slice)).expect("valid rows");
            let mut expected = [(); 3].map(|()| vec![0; width]);
            let mut whole = muts(&mut expected).map(|plane| PlaneMut::new(plane, 0));
            split(Plane::new(&bgra, 0), &mut whole, size).expect("valid planes");
            assert_eq!(planes, expected, "width {width}");

            let mut image = vec![0; width * 4];
            join_row(refs(&planes).map(Vec::as_slice), &mut image).expect("valid rows");
            let mut expected = vec![0; width * 4];
            let whole = refs(&planes).map(|plane| Plane::new(plane, 0));
            join(whole, &mut PlaneMut::new(&mut expected, 0), size).expect("valid planes");
            assert_eq!(image, expected, "width {width}");
        }

        let out_of_bounds = |result| matches!(result, Err(PlaneError::OutOfBounds { .. }));
        let (mut a, mut b, mut c) = ([9; 4], [9; 4], [9; 4]);
        assert!(out_of_bounds(split_row(&[0; 15], [&mut a, &mut b, &mut c])));
        assert!(out_of_bounds(split_row(&[0; 16], [&mut a, &mut b[..3], &mut c])));
        assert!(out_of_bounds(split_row(&[0; 16], [&mut a, &mut b, &mut c[..3]])));
        assert_eq!([a, b, c], [[9; 4]; 3]);
        let mut bgra = [9; 16];
        assert!(out_of_bounds(join_row([&a, &b[..3], &c], &mut bgra)));
        assert!(out_of_bounds(join_row([&a, &b, &c[..3]], &mut bgra)));
        assert!(out_of_bounds(join_row([&a, &b, &c], &mut bgra[..15])));
        assert_eq!(bgra, [9; 16]);
    }
}

#[test]
fn rows_with_alpha_match() {
    type Convert = fn(&[u8], &mut [u8]) -> Result<(), PlaneError>;
    type ConvertImage = fn(Plane<'_, u8>, &mut PlaneMut<'_, u8>, Size) -> Result<(), PlaneError>;
    type Functions = (Convert, fn(&mut [u8]), ConvertImage);
    let functions: [Functions; 2] = [
        (multiply_alpha_row, multiply_alpha_row_in_place, xmf_xpp::multiply_alpha),
        (
            unmultiply_alpha_row,
            unmultiply_alpha_row_in_place,
            xmf_xpp::unmultiply_alpha,
        ),
    ];
    let bgra = noise(ROW_LEN);
    let size = Size { height: 1, ..SIZE };
    for (convert, convert_in_place, convert_image) in functions {
        let (mut separate, mut in_place, mut expected) = (vec![0; ROW_LEN], bgra.clone(), vec![0; ROW_LEN]);
        convert(&bgra, &mut separate).expect("valid rows");
        convert_in_place(&mut in_place);
        convert_image(Plane::new(&bgra, 0), &mut PlaneMut::new(&mut expected, 0), size).expect("valid planes");
        assert_eq!(separate, expected);
        assert_eq!(in_place, expected);
        assert!(convert(&bgra[1..], &mut separate).is_err());
    }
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
