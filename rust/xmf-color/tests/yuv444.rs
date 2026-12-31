//! Checks the conversions of YCbCr 4:4:4.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

mod support;

use support::noise;
use xmf_color::{
    bgra_row_to_yuv444, bgra_to_yuv420, bgra_to_yuv444, scalar, yuv420_to_bgra, yuv444_row_to_bgra, yuv444_to_bgra,
    ConvertError, Plane, PlaneMut, PlaneName, Size, Yuv420, Yuv420Mut, Yuv444, Yuv444Mut,
};

const FILL: u8 = 0xA5;

type Planes = [Vec<u8>; 3];

fn read(planes: &Planes, stride: usize) -> Yuv444<'_> {
    let [y, u, v] = [0, 1, 2].map(|i| Plane {
        data: &planes[i],
        stride,
    });
    Yuv444 { y, u, v }
}

fn write(planes: &mut Planes, stride: usize) -> Yuv444Mut<'_> {
    let [y, u, v] = planes;
    Yuv444Mut {
        y: PlaneMut { data: y, stride },
        u: PlaneMut { data: u, stride },
        v: PlaneMut { data: v, stride },
    }
}

/// Length of a plane whose last row ends without padding.
fn len(row: usize, stride: usize, size: Size) -> usize {
    stride * (size.height - 1) + row
}

/// Widths around the vector size, for all remainders, with bytes between the rows.
#[test]
fn both_directions_match_scalar_for_all_sizes_and_strides() {
    for width in (1..=50).chain([63, 64, 65, 127, 130]) {
        for (height, padding) in [(1, 0), (2, 0), (3, 1), (2, 13)] {
            let size = Size { width, height };
            let (stride, bgra_stride) = (width + padding, width * 4 + padding);

            let bgra = noise(7, len(width * 4, bgra_stride, size));
            let src = Plane {
                data: &bgra,
                stride: bgra_stride,
            };
            let mut expected = [(); 3].map(|()| vec![FILL; len(width, stride, size)]);
            let mut actual = expected.clone();
            scalar::bgra_to_yuv444(src, &mut write(&mut expected, stride), size).expect("valid planes");
            bgra_to_yuv444(src, &mut write(&mut actual, stride), size).expect("valid planes");
            assert_eq!(actual, expected, "{size:?}, padding {padding}");
            assert!((0..height - 1).all(|y| actual[1][y * stride + width..][..padding]
                .iter()
                .all(|&byte| byte == FILL)));

            // All values of Y, U and V, not only those that a color gives.
            let planes = [1, 2, 3].map(|seed| noise(seed, len(width, stride, size)));
            let mut expected = vec![FILL; len(width * 4, bgra_stride, size)];
            let mut actual = expected.clone();
            let plane = |data| PlaneMut {
                data,
                stride: bgra_stride,
            };
            scalar::yuv444_to_bgra(read(&planes, stride), &mut plane(&mut expected), size).expect("valid planes");
            yuv444_to_bgra(read(&planes, stride), &mut plane(&mut actual), size).expect("valid planes");
            assert_eq!(actual, expected, "{size:?}, padding {padding}");
        }
    }
}

#[test]
fn rows_match_whole_frames() {
    for width in 0..=50 {
        let size = Size { width, height: 1 };
        let bgra = noise(5, width * 4);
        let mut whole = [(); 3].map(|()| vec![FILL; width]);
        let src = Plane {
            data: &bgra,
            stride: width * 4,
        };
        bgra_to_yuv444(src, &mut write(&mut whole, width), size).expect("valid planes");
        // The other rows can be longer than needed.
        let [mut y, mut u, mut v] = [width, width + 3, width + 20].map(|len| vec![FILL; len]);
        bgra_row_to_yuv444(&bgra, &mut y, &mut u, &mut v).expect("valid rows");
        assert_eq!(
            [&y, &u[..width], &v[..width]],
            [&whole[0], &whole[1], &whole[2]],
            "{width}"
        );
        assert!(u[width..].iter().chain(&v[width..]).all(|&byte| byte == FILL));

        let mut whole_bgra = vec![FILL; width * 4];
        let mut dst = PlaneMut {
            data: &mut whole_bgra,
            stride: width * 4,
        };
        yuv444_to_bgra(read(&whole, width), &mut dst, size).expect("valid planes");
        let mut row = vec![FILL; width * 4 + 5];
        yuv444_row_to_bgra(&y, &u, &v, &mut row).expect("valid rows");
        assert_eq!(row[..width * 4], whole_bgra, "{width}");
        assert_eq!(row[width * 4..], [FILL; 5]);
    }
}

#[test]
fn known_colors() {
    let colors = [
        ("black", [0, 0, 0], [0, 128, 128]),
        ("white", [255, 255, 255], [254, 128, 128]),
        ("red", [0, 0, 255], [53, 99, 255]),
        ("green", [0, 255, 0], [182, 29, 12]),
        ("blue", [255, 0, 0], [17, 255, 116]),
    ];
    // They are next to each other: none may change its neighbors.
    let bgra: Vec<_> = colors.iter().flat_map(|(_, [b, g, r], _)| [*b, *g, *r, 7]).collect();
    let [mut y, mut u, mut v] = [[0; 5]; 3];
    bgra_row_to_yuv444(&bgra, &mut y, &mut u, &mut v).expect("valid rows");
    for (i, (name, _, yuv)) in colors.iter().enumerate() {
        assert_eq!([y[i], u[i], v[i]], *yuv, "{name}");
    }
}

/// Calls a function with rows of 256 colors, for each value of B, and some or all of the ones of G.
fn for_each_row_of_colors(step: usize, mut check: impl FnMut(&[u8])) {
    for b in (0..=u8::MAX).step_by(step).chain([u8::MAX]) {
        for g in (0..=u8::MAX).step_by(step).chain([u8::MAX]) {
            let row: Vec<_> = (0..=u8::MAX).flat_map(|r| [b, g, r, r]).collect();
            check(&row);
        }
    }
}

/// Compares with 4:2:0, which the tests against the DLL check, and measures the error of both conversions.
fn compare_colors(step: usize) {
    let size = Size { width: 512, height: 2 };
    let mut largest_error = 0;
    for_each_row_of_colors(step, |colors| {
        let [mut y, mut u, mut v] = [[0; 256]; 3];
        bgra_row_to_yuv444(colors, &mut y, &mut u, &mut v).expect("valid rows");

        let blocks: Vec<_> = colors
            .chunks_exact(4)
            .flat_map(|pixel| [pixel, pixel].concat())
            .collect();
        let bgra = [&blocks[..], &blocks[..]].concat();
        let mut expected = [vec![0; 1024], vec![0; 256], vec![0; 256]];
        let [luma, blue, red] = &mut expected;
        let src = Plane {
            data: &bgra,
            stride: 2048,
        };
        let mut dst = Yuv420Mut {
            y: PlaneMut {
                data: luma,
                stride: 512,
            },
            u: PlaneMut {
                data: blue,
                stride: 256,
            },
            v: PlaneMut { data: red, stride: 256 },
        };
        bgra_to_yuv420(src, &mut dst, size).expect("valid planes");
        assert!(expected[0]
            .chunks_exact(2)
            .take(256)
            .zip(&y)
            .all(|(pair, y)| pair == [*y; 2]));
        assert_eq!(expected[1..], [u.to_vec(), v.to_vec()], "{:?}", &colors[..4]);

        let mut back = vec![0; 1024];
        yuv444_row_to_bgra(&y, &u, &v, &mut back).expect("valid rows");
        for (color, back) in colors.chunks_exact(4).zip(back.chunks_exact(4)) {
            assert_eq!(back[3], u8::MAX);
            let error = (0..3).map(|i| color[i].abs_diff(back[i])).max();
            largest_error = largest_error.max(error.unwrap_or_default());
        }
    });
    assert!(largest_error <= 4, "{largest_error}");
}

#[test]
fn some_colors_match_yuv420() {
    compare_colors(15);
}

#[test]
#[ignore = "tries all 16 million colors; run with --release"]
fn all_colors_match_yuv420() {
    compare_colors(1);
}

/// Each value of Y, U and V must give the same color as in 4:2:0.
fn compare_samples(step: usize) {
    let size = Size { width: 512, height: 1 };
    let luma: Vec<_> = (0..=u8::MAX).flat_map(|y| [y, y]).collect();
    for u in (0..=u8::MAX).step_by(step).chain([u8::MAX]) {
        for v in (0..=u8::MAX).step_by(step).chain([u8::MAX]) {
            let (u, v) = ([u; 512], [v; 512]);
            let src = Yuv420 {
                y: Plane {
                    data: &luma,
                    stride: 512,
                },
                u: Plane { data: &u, stride: 256 },
                v: Plane { data: &v, stride: 256 },
            };
            let mut expected = [0; 2048];
            let mut dst = PlaneMut {
                data: &mut expected,
                stride: 2048,
            };
            yuv420_to_bgra(src, &mut dst, size).expect("valid planes");
            let mut actual = [0; 2048];
            yuv444_row_to_bgra(&luma, &u, &v, &mut actual).expect("valid rows");
            assert!(actual == expected, "U {}, V {}", u[0], v[0]);
        }
    }
}

#[test]
fn some_samples_match_yuv420() {
    compare_samples(15);
}

#[test]
#[ignore = "tries all 16 million values; run with --release"]
fn all_samples_match_yuv420() {
    compare_samples(1);
}

/// The chroma planes have the size of the frame, not half of it.
#[test]
fn small_planes_are_refused() {
    let size = Size { width: 4, height: 2 };
    let bgra = [0; 32];
    let src = Plane {
        data: &bgra,
        stride: 16,
    };
    let convert = |lens: [usize; 3], strides: [usize; 3]| {
        let mut planes = lens.map(|len| vec![FILL; len]);
        let [y, u, v] = &mut planes;
        let mut dst = Yuv444Mut {
            y: PlaneMut {
                data: y,
                stride: strides[0],
            },
            u: PlaneMut {
                data: u,
                stride: strides[1],
            },
            v: PlaneMut {
                data: v,
                stride: strides[2],
            },
        };
        let forward = bgra_to_yuv444(src, &mut dst, size);
        if forward.is_err() {
            assert!(planes.iter().flatten().all(|&byte| byte == FILL));
        }
        let [y, u, v] = [0, 1, 2].map(|i| Plane {
            data: &planes[i],
            stride: strides[i],
        });
        let mut back = [0; 32];
        let mut dst = PlaneMut {
            data: &mut back,
            stride: 16,
        };
        assert_eq!(yuv444_to_bgra(Yuv444 { y, u, v }, &mut dst, size), forward);
        forward
    };
    assert_eq!(convert([8; 3], [4; 3]), Ok(()));
    let short = |plane| {
        Err(ConvertError::BufferTooSmall {
            plane,
            len: 7,
            required: 8,
        })
    };
    assert_eq!(convert([8, 7, 8], [4; 3]), short(PlaneName::U));
    assert_eq!(convert([8, 8, 7], [4; 3]), short(PlaneName::V));
    let narrow = Err(ConvertError::StrideTooSmall {
        plane: PlaneName::V,
        stride: 2,
        required: 4,
    });
    assert_eq!(convert([8; 3], [4, 4, 2]), narrow);

    let empty = Size { width: 0, height: 2 };
    let nothing = &mut [(); 3].map(|()| Vec::new());
    assert_eq!(bgra_to_yuv444(src, &mut write(nothing, 0), empty), Ok(()));

    let [mut y, mut u, mut v] = [[0; 4], [FILL; 4], [0; 4]];
    let result = bgra_row_to_yuv444(&bgra, &mut y, &mut u[..3], &mut v);
    let error = |plane, len, required| Err(ConvertError::BufferTooSmall { plane, len, required });
    assert_eq!(result, error(PlaneName::U, 3, 4));
    assert_eq!(
        bgra_row_to_yuv444(&bgra[..15], &mut y, &mut u, &mut v),
        error(PlaneName::Bgra, 15, 16)
    );
    assert_eq!(
        yuv444_row_to_bgra(&y, &u, &v[..1], &mut [0; 16]),
        error(PlaneName::V, 1, 4)
    );
    assert_eq!(
        yuv444_row_to_bgra(&y, &u, &v, &mut [0; 15]),
        error(PlaneName::Bgra, 15, 16)
    );
}
