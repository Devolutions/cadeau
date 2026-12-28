//! Checks that the fast conversions return the same bytes as the scalar ones.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

mod support;

use std::thread;

use support::{noise, Image};
use xmf_color::{
    bgra_to_yuv420, bgra_to_yuv420_rect, scalar, yuv420_to_bgra, yuv420_to_bgra_rect, ConvertError, Plane, PlaneMut,
    PlaneName, Rect, Size,
};

const FILL: u8 = 0xA5;

/// Widths around the vector size, for all remainders, and a few heights.
fn sizes() -> impl Iterator<Item = Size> {
    let widths = (1..=50).chain([63, 64, 65, 127, 130]);
    widths.flat_map(|width| [1, 2, 3, 6, 7].map(|height| Size { width, height }))
}

#[test]
fn forward_matches_scalar_for_all_sizes_and_strides() {
    for size in sizes() {
        for padding in [0, 1, 13] {
            let stride = size.width * 4 + padding;
            // The last row ends without padding, to prove that nothing past it is needed.
            let bgra = noise(7, stride * (size.height - 1) + size.width * 4);
            let src = Plane { data: &bgra, stride };
            let mut expected = Image::new(size, padding, FILL);
            let mut actual = expected.clone();

            scalar::bgra_to_yuv420(src, &mut expected.as_yuv_mut(), size).expect("valid planes");
            bgra_to_yuv420(src, &mut actual.as_yuv_mut(), size).expect("valid planes");
            assert_eq!(actual, expected, "{size:?}, padding {padding}");
        }
    }
}

#[test]
fn backward_matches_scalar_for_all_sizes_and_strides() {
    for size in sizes() {
        for padding in [0, 1, 13] {
            let mut image = Image::new(size, padding, 0);
            for (seed, plane) in (1..).zip(&mut image.planes) {
                support::fill_with_noise(seed, plane);
            }
            let stride = size.width * 4 + padding;
            let mut expected = vec![FILL; stride * size.height];
            let mut actual = expected.clone();

            scalar::yuv420_to_bgra(
                image.as_yuv(),
                &mut PlaneMut {
                    data: &mut expected,
                    stride,
                },
                size,
            )
            .expect("valid planes");
            yuv420_to_bgra(
                image.as_yuv(),
                &mut PlaneMut {
                    data: &mut actual,
                    stride,
                },
                size,
            )
            .expect("valid planes");
            assert_eq!(actual, expected, "{size:?}, padding {padding}");
        }
    }
}

/// Every rectangle must give the bytes of a whole conversion inside its blocks, and leave the rest.
#[test]
fn rectangles_match_the_whole_frame() {
    for size in [Size { width: 41, height: 7 }, Size { width: 40, height: 6 }] {
        let stride = size.width * 4 + 5;
        let bgra = noise(3, stride * size.height);
        let src = Plane { data: &bgra, stride };
        let mut whole = Image::new(size, 3, FILL);
        bgra_to_yuv420(src, &mut whole.as_yuv_mut(), size).expect("valid planes");
        let mut whole_bgra = vec![FILL; stride * size.height];
        yuv420_to_bgra(
            whole.as_yuv(),
            &mut PlaneMut {
                data: &mut whole_bgra,
                stride,
            },
            size,
        )
        .expect("valid planes");

        for rect in rectangles(size) {
            // The rectangle in blocks: first and one past the last, in each direction.
            let empty = rect.width == 0 || rect.height == 0;
            let columns = rect.x / 2..(rect.x + rect.width).div_ceil(2);
            let rows = rect.y / 2..(rect.y + rect.height).div_ceil(2);
            let inside = |x: usize, y: usize| !empty && columns.contains(&x) && rows.contains(&y);

            let mut part = Image::new(size, 3, FILL);
            bgra_to_yuv420_rect(src, &mut part.as_yuv_mut(), size, rect).expect("valid planes");
            for (index, (part, whole)) in part.planes.iter().zip(&whole.planes).enumerate() {
                let (stride, scale) = (whole_stride(size, index), if index == 0 { 2 } else { 1 });
                for (offset, (part, whole)) in part.iter().zip(whole).enumerate() {
                    let expected = if inside(offset % stride / scale, offset / stride / scale) {
                        *whole
                    } else {
                        FILL
                    };
                    assert_eq!(*part, expected, "{rect:?} in {size:?}, plane {index}, byte {offset}");
                }
            }

            let mut part = vec![FILL; stride * size.height];
            let mut dst = PlaneMut {
                data: &mut part,
                stride,
            };
            yuv420_to_bgra_rect(whole.as_yuv(), &mut dst, size, rect).expect("valid planes");
            for (offset, (part, whole)) in part.iter().zip(&whole_bgra).enumerate() {
                let is_inside = inside(offset % stride / 8, offset / stride / 2);
                let expected = if is_inside { *whole } else { FILL };
                assert_eq!(*part, expected, "{rect:?} in {size:?}, byte {offset}");
            }
        }
    }
}

fn whole_stride(size: Size, plane: usize) -> usize {
    Image::new(size, 3, 0).strides[plane]
}

fn rectangles(size: Size) -> impl Iterator<Item = Rect> {
    let columns = [
        (0, 1),
        (1, 1),
        (1, 34),
        (2, 32),
        (3, 0),
        (5, 35),
        (size.width - 1, 1),
        (0, size.width),
    ];
    let rows = [
        (0, 1),
        (1, 2),
        (2, 2),
        (3, 0),
        (5, 1),
        (size.height - 1, 1),
        (0, size.height),
    ];
    columns
        .into_iter()
        .flat_map(move |(x, width)| rows.map(|(y, height)| Rect { x, y, width, height }))
}

#[test]
fn known_colors() {
    for (bgra, yuv) in [
        ([0, 0, 0, 0], [0, 128, 128]),
        ([255, 255, 255, 0], [254, 128, 128]),
        ([255, 0, 0, 9], [17, 255, 116]),
        ([0, 255, 0, 9], [182, 29, 12]),
        ([0, 0, 255, 9], [53, 99, 255]),
    ] {
        let size = Size { width: 32, height: 2 };
        let src = bgra.repeat(64);
        let mut image = Image::new(size, 0, FILL);
        bgra_to_yuv420(
            Plane {
                data: &src,
                stride: 128,
            },
            &mut image.as_yuv_mut(),
            size,
        )
        .expect("valid planes");
        for (plane, value) in image.planes.iter().zip(yuv) {
            assert!(
                plane.iter().all(|byte| *byte == value),
                "{bgra:?}: {plane:?}, not {value}"
            );
        }
    }
}

/// C divides by 4 even when an odd edge cuts the block, so its chroma is weaker.
#[test]
fn odd_edges_weaken_chroma() {
    let size = Size { width: 3, height: 3 };
    let blue = [255, 0, 0, 255].repeat(9);
    let mut image = Image::new(size, 0, 0);
    bgra_to_yuv420(
        Plane {
            data: &blue,
            stride: 12,
        },
        &mut image.as_yuv_mut(),
        size,
    )
    .expect("valid planes");
    assert_eq!(image.planes[1], [255, 191, 191, 159]);
}

/// Splits `0..=255` of one channel over threads, and gives each value to `check`.
fn for_each_level(step: usize, check: impl Fn(u8) + Sync) {
    let levels: Vec<u8> = levels(step).collect();
    let threads = thread::available_parallelism().map_or(4, |count| count.get().div_ceil(4));
    thread::scope(|scope| {
        for part in levels.chunks(levels.len().div_ceil(threads)) {
            let check = &check;
            scope.spawn(move || part.iter().copied().for_each(check));
        }
    });
}

/// Every `step`th value, and always 255.
fn levels(step: usize) -> impl Iterator<Item = u8> + Clone {
    (0..255).step_by(step).chain([255])
}

/// Compares frames where every block has a single color. All averages of a block are covered
/// this way, as chroma depends only on them, and all colors are covered for luma.
fn compare_colors_forward(step: usize) {
    for_each_level(step, |r| {
        let row: Vec<u8> = levels(step)
            .flat_map(|g| levels(step).flat_map(move |b| [b, g, r, 0x5A, b, g, r, 0xFF]))
            .collect();
        let size = Size {
            width: row.len() / 4,
            height: 2,
        };
        let bgra = row.repeat(2);
        let src = Plane {
            data: &bgra,
            stride: row.len(),
        };
        let mut expected = Image::new(size, 0, 0);
        let mut actual = Image::new(size, 0, 1);
        scalar::bgra_to_yuv420(src, &mut expected.as_yuv_mut(), size).expect("valid planes");
        bgra_to_yuv420(src, &mut actual.as_yuv_mut(), size).expect("valid planes");
        assert!(actual == expected, "red {r}");
    });
}

fn compare_colors_backward(step: usize) {
    for_each_level(step, |luma| {
        let pairs = levels(step).flat_map(|u| levels(step).map(move |v| (u, v)));
        let (u, v): (Vec<u8>, Vec<u8>) = pairs.unzip();
        let size = Size {
            width: 2 * u.len(),
            height: 1,
        };
        let image = Image {
            strides: [size.width, u.len(), v.len()],
            planes: [vec![luma; size.width], u, v],
        };
        let stride = size.width * 4;
        let (mut expected, mut actual) = (vec![0; stride], vec![1; stride]);
        scalar::yuv420_to_bgra(
            image.as_yuv(),
            &mut PlaneMut {
                data: &mut expected,
                stride,
            },
            size,
        )
        .expect("valid planes");
        yuv420_to_bgra(
            image.as_yuv(),
            &mut PlaneMut {
                data: &mut actual,
                stride,
            },
            size,
        )
        .expect("valid planes");
        assert!(actual == expected, "luma {luma}");
    });
}

#[test]
fn sampled_colors_match_scalar() {
    compare_colors_forward(9);
    compare_colors_backward(9);
}

#[test]
#[ignore = "tries all 16 million colors; run with --release"]
fn all_colors_match_scalar_forward() {
    compare_colors_forward(1);
}

#[test]
#[ignore = "tries all 16 million colors; run with --release"]
fn all_colors_match_scalar_backward() {
    compare_colors_backward(1);
}

#[test]
fn empty_frames_do_nothing() {
    for size in [Size { width: 0, height: 5 }, Size { width: 5, height: 0 }] {
        let mut image = Image {
            planes: Default::default(),
            strides: [0; 3],
        };
        bgra_to_yuv420(Plane { data: &[], stride: 0 }, &mut image.as_yuv_mut(), size).expect("empty frame");
        yuv420_to_bgra(
            image.as_yuv(),
            &mut PlaneMut {
                data: &mut [],
                stride: 0,
            },
            size,
        )
        .expect("empty frame");
    }
}

#[test]
fn short_buffers_and_strides_are_refused() {
    let size = Size { width: 5, height: 3 };
    let good = Image {
        planes: [vec![0; 15], vec![0; 6], vec![0; 6]],
        strides: [5, 3, 3],
    };
    let bgra = [0; 60];
    let convert = |image: &mut Image, data: &[u8], stride: usize| {
        let mut out = data.to_vec();
        let forward = bgra_to_yuv420(Plane { data, stride }, &mut image.as_yuv_mut(), size);
        let backward = yuv420_to_bgra(image.as_yuv(), &mut PlaneMut { data: &mut out, stride }, size);
        assert_eq!(forward, backward);
        forward
    };

    assert_eq!(convert(&mut good.clone(), &bgra, 20), Ok(()));

    let too_short = |plane, len, required| Err(ConvertError::BufferTooSmall { plane, len, required });
    let too_narrow = |plane, stride, required| {
        Err(ConvertError::StrideTooSmall {
            plane,
            stride,
            required,
        })
    };
    assert_eq!(
        convert(&mut good.clone(), &bgra[1..], 20),
        too_short(PlaneName::Bgra, 59, 60)
    );
    assert_eq!(
        convert(&mut good.clone(), &bgra, 19),
        too_narrow(PlaneName::Bgra, 19, 20)
    );

    for (index, plane) in [PlaneName::Y, PlaneName::U, PlaneName::V].into_iter().enumerate() {
        let (len, stride) = (good.planes[index].len(), good.strides[index]);
        let mut image = good.clone();
        image.planes[index].pop();
        assert_eq!(convert(&mut image, &bgra, 20), too_short(plane, len - 1, len));
        let mut image = good.clone();
        image.strides[index] -= 1;
        assert_eq!(convert(&mut image, &bgra, 20), too_narrow(plane, stride - 1, stride));
    }
}

#[test]
fn huge_sizes_are_refused() {
    let mut image = Image {
        planes: Default::default(),
        strides: [usize::MAX; 3],
    };
    let src = Plane {
        data: &[],
        stride: usize::MAX,
    };
    for size in [
        Size {
            width: usize::MAX,
            height: 1,
        },
        Size {
            width: 1,
            height: usize::MAX,
        },
    ] {
        let result = bgra_to_yuv420(src, &mut image.as_yuv_mut(), size);
        assert_eq!(result, Err(ConvertError::SizeOverflow { size }));
    }
}

#[test]
fn rectangles_outside_the_frame_are_refused() {
    let size = Size { width: 4, height: 4 };
    let bgra = [0; 64];
    let mut image = Image::new(size, 0, 0);
    for (x, y, width, height) in [
        (1, 0, 4, 1),
        (0, 1, 1, 4),
        (5, 0, 0, 0),
        (usize::MAX, 0, 2, 1),
        (0, 2, 1, usize::MAX),
    ] {
        let rect = Rect { x, y, width, height };
        let result = bgra_to_yuv420_rect(
            Plane {
                data: &bgra,
                stride: 16,
            },
            &mut image.as_yuv_mut(),
            size,
            rect,
        );
        assert_eq!(result, Err(ConvertError::RectOutOfBounds { rect, size }));
    }
}
