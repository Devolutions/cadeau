//! Checks the two views of AVC444, against versions that follow the formulas.

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

mod support;

use std::thread;

use support::{noise, read_yuv444, write_yuv444, Image};
use xmf_color::{
    avc444_to_bgra, avc444_to_yuv444, bgra_to_avc444, bgra_to_avc444_blocks, bgra_to_avc444_changes, bgra_to_yuv420,
    bgra_to_yuv444, scalar, yuv444_to_bgra, Avc444, Avc444Block, Avc444Changes, Avc444Layout, Avc444Mut, ChromaFilter,
    ConvertError, Nv12, Plane, PlaneMut, PlaneName, Rect, Size, Threads, Yuv420, Yuv444,
};

const FILL: u8 = 0xA5;
const LAYOUTS: [Avc444Layout; 2] = [Avc444Layout::V1, Avc444Layout::V2];
const FILTERS: [ChromaFilter; 3] = [ChromaFilter::Threshold, ChromaFilter::Always, ChromaFilter::Off];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Views {
    main: Image,
    auxiliary: Image,
    size: Size,
}

impl Views {
    /// Views for a frame of this size.
    fn new(size: Size, padding: usize) -> Self {
        let size = Size {
            width: size.width.next_multiple_of(16),
            height: size.height.next_multiple_of(16),
        };
        let image = Image::new(size, padding, FILL);
        Self {
            main: image.clone(),
            auxiliary: image,
            size,
        }
    }

    fn with_noise(size: Size, padding: usize) -> Self {
        let mut views = Self::new(size, padding);
        for (seed, plane) in (1..).zip(views.main.planes.iter_mut().chain(&mut views.auxiliary.planes)) {
            support::fill_with_noise(seed, plane);
        }
        views
    }

    fn read(&self, layout: Avc444Layout) -> Avc444<Yuv420<'_>> {
        Avc444 {
            main: self.main.as_yuv(),
            auxiliary: self.auxiliary.as_yuv(),
            size: self.size,
            layout,
        }
    }

    fn write(&mut self, layout: Avc444Layout) -> Avc444Mut<'_> {
        Avc444Mut {
            main: Some(self.main.as_yuv_mut()),
            auxiliary: Some(self.auxiliary.as_yuv_mut()),
            size: self.size,
            layout,
        }
    }
}

/// Runs the work on 4 threads.
fn on_threads(work: &(dyn Fn() + Sync)) {
    thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(work);
        }
        work();
    });
}

fn sizes() -> impl Iterator<Item = Size> {
    let widths = [1, 2, 3, 15, 16, 17, 31, 33, 50, 64];
    widths
        .into_iter()
        .flat_map(|width| [1, 2, 15, 16, 17, 35].map(|height| Size { width, height }))
}

/// Rectangles with all kinds of edges.
fn rects(size: Size) -> Vec<Rect> {
    let edges = |end: usize| {
        let starts = [0, 1, 2, 7, 15, 16, 19];
        let lens = [1, 2, 3, 16, 18, 31, 33];
        let all = starts.into_iter().flat_map(move |start| lens.map(|len| (start, len)));
        all.filter(move |(start, len)| start + len <= end).chain([(0, end)])
    };
    let rows: Vec<_> = edges(size.height).collect();
    let columns = edges(size.width);
    // Each kind of columns with some kinds of rows.
    let pairs = columns.enumerate().flat_map(|(i, column)| {
        let rows = rows.iter().skip(i % 5).step_by(5);
        rows.map(move |row| (column, *row)).collect::<Vec<_>>()
    });
    pairs
        .map(|((x, width), (y, height))| Rect { x, y, width, height })
        .collect()
}

fn contains(rect: Rect, x: usize, y: usize) -> bool {
    (rect.x..rect.x + rect.width).contains(&x) && (rect.y..rect.y + rect.height).contains(&y)
}

#[test]
fn joining_matches_scalar_for_all_sizes() {
    for size in sizes() {
        for padding in [0, 5] {
            let views = Views::with_noise(size, padding);
            let stride = size.width * 4 + padding;
            let len = stride * (size.height - 1) + size.width * 4;
            for (layout, filter) in LAYOUTS
                .into_iter()
                .flat_map(|layout| FILTERS.map(|filter| (layout, filter)))
            {
                let mut expected = vec![FILL; len];
                let mut actual = expected.clone();
                let mut dst = PlaneMut {
                    data: &mut expected,
                    stride,
                };
                scalar::avc444_to_bgra(&views.read(layout), filter, &mut dst, size).expect("valid planes");
                let mut dst = PlaneMut {
                    data: &mut actual,
                    stride,
                };
                let whole = [Rect::whole(size)];
                avc444_to_bgra(&views.read(layout), filter, &mut dst, size, &whole, Threads::NONE)
                    .expect("valid planes");
                assert!(actual == expected, "{size:?}, {layout:?}, {filter:?}");

                // The same colors through a 4:4:4 picture.
                let mut planes = [(); 3].map(|()| vec![FILL; size.width * size.height]);
                avc444_to_yuv444(
                    &views.read(layout),
                    filter,
                    &mut write_yuv444(&mut planes, size.width),
                    size,
                    &whole,
                    Threads::NONE,
                )
                .expect("valid planes");
                let mut actual = vec![FILL; len];
                let mut dst = PlaneMut {
                    data: &mut actual,
                    stride,
                };
                yuv444_to_bgra(read_yuv444(&planes, size.width), &mut dst, size).expect("valid planes");
                assert!(actual == expected, "{size:?}, {layout:?}, {filter:?}, 4:4:4");
            }
        }
    }
}

/// Some decoders only give the rows that are visible.
#[test]
fn the_second_layout_does_not_need_the_cropped_rows() {
    for size in sizes() {
        let views = Views::with_noise(size, 0);
        let whole = views.read(Avc444Layout::V2);
        let mut cropped = whole;
        cropped.size.height = size.height.next_multiple_of(2);
        for view in [&mut cropped.main, &mut cropped.auxiliary] {
            view.y.data = &view.y.data[..view.y.stride * cropped.size.height];
            view.u.data = &view.u.data[..view.u.stride * cropped.size.height / 2];
            view.v.data = &view.v.data[..view.v.stride * cropped.size.height / 2];
        }
        let stride = size.width * 4;
        let [expected, actual] = [whole, cropped].map(|src| {
            let mut bgra = vec![FILL; stride * size.height];
            let mut dst = PlaneMut {
                data: &mut bgra,
                stride,
            };
            let rects = [Rect::whole(size)];
            avc444_to_bgra(&src, ChromaFilter::Threshold, &mut dst, size, &rects, Threads::NONE).expect("valid planes");
            bgra
        });
        assert!(actual == expected, "{size:?}");
    }
}

#[test]
fn joining_nv12_gives_the_same_pictures() {
    for size in sizes() {
        let views = Views::with_noise(size, 5);
        let interleaved = [&views.main, &views.auxiliary].map(|image| image.interleave_chroma(3));
        let stride = size.width * 4;
        // Whole and with odd edges.
        let inner = Rect {
            x: size.width / 3,
            y: size.height / 3,
            width: size.width.div_ceil(2),
            height: size.height.div_ceil(2),
        };
        for (layout, rect) in LAYOUTS
            .into_iter()
            .flat_map(|layout| [Rect::whole(size), inner].map(|rect| (layout, rect)))
        {
            let nv12 = [0, 1].map(|i| {
                let image = [&views.main, &views.auxiliary][i];
                Nv12 {
                    y: image.as_yuv().y,
                    uv: Plane {
                        data: &interleaved[i],
                        stride: image.strides[1] * 2 + 3,
                    },
                }
            });
            let from_nv12 = Avc444 {
                main: nv12[0],
                auxiliary: nv12[1],
                size: views.size,
                layout,
            };
            let mut expected = vec![FILL; stride * size.height];
            let mut actual = expected.clone();
            let filter = ChromaFilter::Threshold;
            let mut dst = PlaneMut {
                data: &mut expected,
                stride,
            };
            avc444_to_bgra(&views.read(layout), filter, &mut dst, size, &[rect], Threads::NONE).expect("valid planes");
            let mut dst = PlaneMut {
                data: &mut actual,
                stride,
            };
            avc444_to_bgra(&from_nv12, filter, &mut dst, size, &[rect], Threads::NONE).expect("valid planes");
            assert!(actual == expected, "{layout:?}, {size:?}");

            let mut short = from_nv12;
            short.auxiliary.uv.data = &short.auxiliary.uv.data[..views.size.width - 1];
            let mut dst = PlaneMut {
                data: &mut actual,
                stride,
            };
            let error = avc444_to_bgra(&short, filter, &mut dst, size, &[rect], Threads::NONE);
            assert!(matches!(
                error,
                Err(ConvertError::BufferTooSmall {
                    plane: PlaneName::AuxiliaryUv,
                    ..
                })
            ));
        }
    }
}

#[test]
fn joining_only_writes_the_rectangles() {
    let size = Size { width: 61, height: 43 };
    let views = Views::with_noise(size, 3);
    let stride = size.width * 4 + 7;
    for layout in LAYOUTS {
        let whole = |rects: &[Rect]| {
            let mut bgra = vec![FILL; stride * size.height];
            let mut dst = PlaneMut {
                data: &mut bgra,
                stride,
            };
            let filter = ChromaFilter::Threshold;
            avc444_to_bgra(&views.read(layout), filter, &mut dst, size, rects, Threads::NONE).expect("valid planes");

            let mut planes = [(); 3].map(|()| vec![FILL; stride * size.height]);
            let mut dst = write_yuv444(&mut planes, stride);
            avc444_to_yuv444(&views.read(layout), filter, &mut dst, size, rects, Threads::NONE).expect("valid planes");
            (bgra, planes)
        };
        let (all, all_planes) = whole(&[Rect::whole(size)]);
        for rect in rects(size) {
            let (bgra, planes) = whole(&[rect]);
            for (i, (actual, expected)) in bgra.iter().zip(&all).enumerate() {
                let is_inside = contains(rect, i % stride / 4, i / stride);
                assert_eq!(
                    *actual,
                    if is_inside { *expected } else { FILL },
                    "{layout:?}, {rect:?}, byte {i}"
                );
            }
            for (actual, expected) in planes.iter().zip(&all_planes) {
                for (i, (actual, expected)) in actual.iter().zip(expected).enumerate() {
                    let is_inside = contains(rect, i % stride, i / stride);
                    assert_eq!(
                        *actual,
                        if is_inside { *expected } else { FILL },
                        "{layout:?}, {rect:?}, sample {i}"
                    );
                }
            }
        }
    }
}

#[test]
fn splitting_matches_scalar_for_all_sizes() {
    for size in sizes() {
        for padding in [0, 5] {
            let stride = size.width * 4 + padding;
            let bgra = noise(7, stride * (size.height - 1) + size.width * 4);
            let src = Plane { data: &bgra, stride };
            for layout in LAYOUTS {
                let mut expected = Views::new(size, padding);
                let mut actual = expected.clone();
                scalar::bgra_to_avc444(src, size, &mut expected.write(layout)).expect("valid planes");
                let whole = [Rect::whole(size)];
                bgra_to_avc444(src, size, &mut actual.write(layout), &whole, Threads::NONE).expect("valid planes");
                assert!(actual == expected, "{size:?}, {layout:?}");
            }
        }
    }
}

/// All the samples that change with a pixel of the rectangle are written, and the others stay or get the right value.
#[test]
fn splitting_updates_what_a_rectangle_changes() {
    let size = Size { width: 61, height: 43 };
    let stride = size.width * 4;
    let before = noise(7, stride * size.height);
    let noise = noise(8, stride * size.height);
    for layout in LAYOUTS {
        for rect in rects(size) {
            let mut after = before.clone();
            for line in rect.y..rect.y + rect.height {
                let range = line * stride + rect.x * 4..line * stride + (rect.x + rect.width) * 4;
                after[range.clone()].copy_from_slice(&noise[range]);
            }
            let mut actual = Views::new(size, 3);
            let mut expected = actual.clone();
            let split = |bgra: &[u8], views: &mut Views, part: Rect| {
                let src = Plane { data: bgra, stride };
                bgra_to_avc444(src, size, &mut views.write(layout), &[part], Threads::NONE).expect("valid planes");
            };
            split(&after, &mut expected, Rect::whole(size));
            split(&before, &mut actual, Rect::whole(size));
            split(&after, &mut actual, rect);
            assert!(actual == expected, "{layout:?}, {rect:?}");
        }
    }
}

#[test]
fn threads_give_the_same_result() {
    let size = Size {
        width: 700,
        height: 509,
    };
    let stride = size.width * 4;
    let bgra = noise(3, stride * size.height);
    let src = Plane { data: &bgra, stride };
    // They overlap, and have enough pixels for the threads.
    let rects = [
        Rect {
            x: 3,
            y: 17,
            width: 650,
            height: 300,
        },
        Rect {
            x: 101,
            y: 211,
            width: 599,
            height: 298,
        },
        Rect {
            x: 0,
            y: 490,
            width: 1,
            height: 1,
        },
        Rect {
            x: 9,
            y: 9,
            width: 0,
            height: 20,
        },
    ];
    for layout in LAYOUTS {
        let convert = |threads: Threads<'_>| {
            let mut views = Views::new(size, 0);
            bgra_to_avc444(src, size, &mut views.write(layout), &rects, threads).expect("valid planes");
            let mut bgra = vec![FILL; stride * size.height];
            let mut dst = PlaneMut {
                data: &mut bgra,
                stride,
            };
            let filter = ChromaFilter::Threshold;
            avc444_to_bgra(&views.read(layout), filter, &mut dst, size, &rects, threads).expect("valid planes");
            let mut planes = [(); 3].map(|()| vec![FILL; size.width * size.height]);
            let mut dst = write_yuv444(&mut planes, size.width);
            avc444_to_yuv444(&views.read(layout), filter, &mut dst, size, &rects, threads).expect("valid planes");
            (views, bgra, planes)
        };
        let expected = convert(Threads::NONE);
        assert!(convert(Threads::new(&on_threads)) == expected, "{layout:?}");
        // This one does nothing at all.
        assert!(convert(Threads::new(&|_| ())) == expected, "{layout:?}");
    }
}

/// Changes of one pixel are found in the views that they are in, wherever they are.
#[test]
fn changes_are_found() {
    let size = Size {
        width: 700,
        height: 300,
    };
    let stride = size.width * 4;
    let mut bgra = noise(3, stride * size.height);
    let (left, right) = (
        Rect {
            width: 350,
            ..Rect::whole(size)
        },
        Rect {
            x: 350,
            width: 350,
            ..Rect::whole(size)
        },
    );
    let rects = [left, Rect::default(), right];
    for layout in LAYOUTS {
        for threads in [Threads::NONE, Threads::new(&on_threads)] {
            let mut views = Views::new(size, 0);
            let mut split = |bgra: &[u8]| {
                let src = Plane { data: bgra, stride };
                let mut dst = views.write(layout);
                let changes = bgra_to_avc444_changes(src, size, &mut dst, &rects, threads).expect("valid planes");
                let mut expected = Views::new(size, 0);
                let whole = [Rect::whole(size)];
                bgra_to_avc444(src, size, &mut expected.write(layout), &whole, Threads::NONE).expect("valid planes");
                assert!(views == expected);
                changes
                    .iter()
                    .map(|changes| (changes.main, changes.auxiliary))
                    .collect::<Vec<_>>()
            };
            let none = (false, false);
            assert_eq!(split(&bgra), [(true, true), none, (true, true)]);
            assert_eq!(split(&bgra), [none; 3]);
            for (x, y) in [(0, 0), (1, 0), (0, 1), (333, 299), (200, 131)] {
                // Blue changes Y, and U a lot. Without the averages, U of the first pixel would be in no view.
                let blue = &mut bgra[y * stride + x * 4];
                *blue ^= 0x80;
                let changes = split(&bgra);
                assert_eq!(
                    changes,
                    [(true, x % 2 == 1 || y % 2 == 1), none, none],
                    "{layout:?}, {x}, {y}"
                );
            }
        }
    }

    // Only the main view changes with a text in black and white.
    let mut views = Views::new(size, 0);
    for (value, expected) in [(255, (true, true)), (0, (true, false))] {
        let gray = vec![value; stride * size.height];
        let src = Plane { data: &gray, stride };
        let mut dst = views.write(Avc444Layout::V2);
        let changes = bgra_to_avc444_changes(src, size, &mut dst, &[left], Threads::NONE).expect("valid planes");
        let (main, auxiliary) = expected;
        assert_eq!(changes, [Avc444Changes { main, auxiliary }]);
    }
}

/// Whether a pixel of a block that some view has is more than 1 away from the average of its 2x2 pixels, in U or V.
fn has_details(main: &Yuv420<'_>, full: &Yuv444<'_>, size: Size, [column, row]: [usize; 2]) -> bool {
    let inside = |x: usize, y: usize| [x.min(size.width - 1), y.min(size.height - 1)];
    let places = (0..16).flat_map(|y| (0..16).map(move |x| [x, y]));
    places.filter(|[x, y]| x % 2 + y % 2 > 0).any(|[x, y]| {
        let (x, y) = (16 * column + x, 16 * row + y);
        let [full_x, full_y] = inside(x, y);
        [(main.u, full.u), (main.v, full.v)].iter().any(|(average, samples)| {
            let average = average.data[y / 2 * average.stride + x / 2];
            average.abs_diff(samples.data[full_y * samples.stride + full_x]) > 1
        })
    })
}

/// The blocks get the same views as the rectangles, and what is said about them is right.
#[test]
fn blocks_match_the_rectangles() {
    let large = Size {
        width: 700,
        height: 300,
    };
    for size in sizes().chain([large]) {
        let (stride, columns) = (size.width * 4 + 5, size.width.div_ceil(16));
        let mut bgra = noise(3, stride * size.height);
        // Half of the blocks are gray, with few details.
        for (i, pixel) in bgra.chunks_exact_mut(stride).enumerate().flat_map(|(y, row)| {
            row.chunks_exact_mut(4)
                .enumerate()
                .map(move |(x, pixel)| (x / 16 + y / 16, pixel))
        }) {
            if i % 2 == 0 {
                pixel.copy_from_slice(&[90, 90, 90 + pixel[2] % 4, 0]);
            }
        }
        let count = columns * size.height.div_ceil(16);
        for (layout, threads) in LAYOUTS
            .into_iter()
            .flat_map(|layout| [(layout, Threads::NONE), (layout, Threads::new(&on_threads))])
        {
            let (mut views, mut expected) = (Views::new(size, 3), Views::new(size, 3));
            let mut blocks = vec![Avc444Block::default(); count];
            let mut bgra = bgra.clone();
            for step in 0..4 {
                for (i, block) in blocks.iter_mut().enumerate() {
                    block.is_selected = step == 0 || i % 3 != step;
                }
                let before = blocks.clone();
                let src = Plane { data: &bgra, stride };
                let mut dst = views.write(layout);
                bgra_to_avc444_blocks(src, size, &mut dst, &mut blocks, threads).expect("valid planes");

                let rect = |i: usize| {
                    let (x, y) = (i % columns * 16, i / columns * 16);
                    let (width, height) = ((size.width - x).min(16), (size.height - y).min(16));
                    Rect { x, y, width, height }
                };
                let selected: Vec<_> = (0..count).filter(|&i| blocks[i].is_selected).collect();
                let rects: Vec<_> = selected.iter().map(|&i| rect(i)).collect();
                let mut dst = expected.write(layout);
                let changes = bgra_to_avc444_changes(src, size, &mut dst, &rects, Threads::NONE).expect("valid planes");
                assert!(views == expected, "{size:?}, {layout:?}, {step}");

                let mut samples = [0; 3].map(|_| vec![0; size.width * size.height]);
                bgra_to_yuv444(src, &mut write_yuv444(&mut samples, size.width), size).expect("valid planes");
                let (main, full) = (views.main.as_yuv(), read_yuv444(&samples, size.width));
                for (i, (block, before)) in blocks.iter().zip(&before).enumerate() {
                    let Some(k) = selected.iter().position(|&selected| selected == i) else {
                        assert_eq!(block, before);
                        continue;
                    };
                    assert_eq!((block.main, block.auxiliary), (changes[k].main, changes[k].auxiliary));
                    let expected = has_details(&main, &full, size, [i % columns, i / columns]);
                    assert_eq!(block.has_details, expected, "{size:?}, {layout:?}, {i}");
                }
                for (i, byte) in bgra.iter_mut().enumerate() {
                    if i % 997 == step {
                        *byte ^= 0x50;
                    }
                }
            }
        }
    }
}

/// A view that is not there changes nothing in the other one, and wrong lists of blocks are refused.
#[test]
fn blocks_can_leave_out_a_view() {
    let size = Size { width: 50, height: 35 };
    let bgra = noise(7, 200 * 35);
    let src = Plane {
        data: &bgra,
        stride: 200,
    };
    let selected = Avc444Block {
        is_selected: true,
        ..Avc444Block::default()
    };
    for layout in LAYOUTS {
        let convert = |has_main: bool, has_auxiliary: bool| {
            let (mut views, mut blocks) = (Views::new(size, 0), [selected; 12]);
            let mut dst = views.write(layout);
            dst.main = dst.main.filter(|_| has_main);
            dst.auxiliary = dst.auxiliary.filter(|_| has_auxiliary);
            bgra_to_avc444_blocks(src, size, &mut dst, &mut blocks, Threads::NONE).expect("valid planes");
            (views, blocks)
        };
        let (both, blocks) = convert(true, true);
        assert_eq!(
            blocks,
            [Avc444Block {
                main: true,
                auxiliary: true,
                has_details: true,
                ..selected
            }; 12]
        );
        let (main, blocks) = convert(true, false);
        assert!(main.main == both.main && main.auxiliary == Views::new(size, 0).auxiliary);
        assert_eq!(blocks, [Avc444Block { main: true, ..selected }; 12]);
        let (auxiliary, blocks) = convert(false, true);
        assert!(auxiliary.auxiliary == both.auxiliary && auxiliary.main == Views::new(size, 0).main);
        assert_eq!(
            blocks,
            [Avc444Block {
                auxiliary: true,
                has_details: true,
                ..selected
            }; 12]
        );

        for len in [0, 11, 13] {
            let (mut views, mut blocks) = (Views::new(size, 0), vec![selected; len]);
            let result = bgra_to_avc444_blocks(src, size, &mut views.write(layout), &mut blocks, Threads::NONE);
            assert_eq!(result, Err(ConvertError::BlockCount { len, required: 12 }));
            assert!(views == Views::new(size, 0));
        }
        let short = Plane {
            data: &bgra[1..],
            stride: 200,
        };
        let mut views = Views::new(size, 0);
        let result = bgra_to_avc444_blocks(
            short,
            size,
            &mut views.write(layout),
            &mut [selected; 12],
            Threads::NONE,
        );
        assert!(matches!(result, Err(ConvertError::BufferTooSmall { .. })));
    }
}

#[test]
fn a_view_can_be_left_out() {
    let size = Size { width: 40, height: 20 };
    let bgra = noise(3, size.width * 4 * size.height);
    let src = Plane {
        data: &bgra,
        stride: size.width * 4,
    };
    let whole = [Rect::whole(size)];
    for layout in LAYOUTS {
        let mut both = Views::new(size, 0);
        bgra_to_avc444(src, size, &mut both.write(layout), &whole, Threads::NONE).expect("valid planes");

        let mut views = Views::new(size, 0);
        let mut main = views.write(layout);
        main.auxiliary = None;
        bgra_to_avc444(src, size, &mut main, &whole, Threads::NONE).expect("valid planes");
        assert_eq!(views.main, both.main);
        assert_eq!(views.auxiliary, Views::new(size, 0).auxiliary);

        let mut views = Views::new(size, 0);
        let mut auxiliary = views.write(layout);
        auxiliary.main = None;
        bgra_to_avc444(src, size, &mut auxiliary, &whole, Threads::NONE).expect("valid planes");
        assert_eq!(views.main, Views::new(size, 0).main);
        assert_eq!(views.auxiliary, both.auxiliary);
    }
}

/// The views lose nothing but the rounding of the average, so joining them gives the colors of 4:4:4.
#[test]
fn both_ways_keep_the_chroma() {
    let size = Size { width: 64, height: 48 };
    let bgra = noise(11, size.width * 4 * size.height);
    let src = Plane {
        data: &bgra,
        stride: size.width * 4,
    };
    let mut expected = [(); 3].map(|()| vec![FILL; size.width * size.height]);
    bgra_to_yuv444(src, &mut write_yuv444(&mut expected, size.width), size).expect("valid planes");
    let whole = [Rect::whole(size)];
    for layout in LAYOUTS {
        let mut views = Views::new(size, 0);
        bgra_to_avc444(src, size, &mut views.write(layout), &whole, Threads::NONE).expect("valid planes");
        for (filter, largest_error) in [(ChromaFilter::Always, 2), (ChromaFilter::Threshold, 31)] {
            let mut actual = [(); 3].map(|()| vec![FILL; size.width * size.height]);
            let mut dst = write_yuv444(&mut actual, size.width);
            avc444_to_yuv444(&views.read(layout), filter, &mut dst, size, &whole, Threads::NONE).expect("valid planes");
            assert_eq!(actual[0], expected[0], "{layout:?}");
            for (actual, expected) in actual[1..].iter().zip(&expected[1..]) {
                for (i, (actual, expected)) in actual.iter().zip(expected).enumerate() {
                    let is_average = i % 2 == 0 && i / size.width % 2 == 0;
                    let limit = if is_average { largest_error } else { 0 };
                    assert!(
                        actual.abs_diff(*expected) <= limit,
                        "{layout:?}, {filter:?}, sample {i}"
                    );
                }
            }
        }
    }
}

/// A picture without any change of color in a block has the same main view as in 4:2:0.
#[test]
fn main_view_is_an_ordinary_picture() {
    let size = Size { width: 32, height: 16 };
    let colors = noise(5, 16 * 8 * 4);
    let mut bgra = vec![0; size.width * 4 * size.height];
    for (i, pixel) in bgra.chunks_exact_mut(4).enumerate() {
        let block = i / size.width / 2 * 16 + i % size.width / 2;
        pixel.copy_from_slice(&colors[block * 4..][..4]);
    }
    let src = Plane {
        data: &bgra,
        stride: size.width * 4,
    };
    let mut expected = Image::new(size, 0, FILL);
    bgra_to_yuv420(src, &mut expected.as_yuv_mut(), size).expect("valid planes");
    let mut views = Views::new(size, 0);
    let whole = [Rect::whole(size)];
    bgra_to_avc444(src, size, &mut views.write(Avc444Layout::V1), &whole, Threads::NONE).expect("valid planes");
    assert_eq!(views.main, expected);
}

#[test]
fn places_of_the_samples() {
    // Each pixel has its own U, through blue. The rest of the colors is black.
    let size = Size { width: 16, height: 16 };
    let bgra: Vec<u8> = (0..=255).flat_map(|i| [i, 0, 0, 255]).collect();
    let src = Plane {
        data: &bgra,
        stride: 64,
    };
    let u = |x: usize, y: usize| u8::try_from((y * 16 + x) / 2 + 128).expect("it is less than 256");
    let whole = [Rect::whole(size)];

    let mut views = Views::new(size, 0);
    bgra_to_avc444(src, size, &mut views.write(Avc444Layout::V1), &whole, Threads::NONE).expect("valid planes");
    let [luma, chroma, _] = &views.auxiliary.planes;
    assert_eq!([luma[0], luma[5], luma[7 * 16 + 15]], [u(0, 1), u(5, 1), u(15, 15)]);
    assert_eq!([chroma[0], chroma[7 * 8 + 7]], [u(1, 0), u(15, 14)]);

    bgra_to_avc444(src, size, &mut views.write(Avc444Layout::V2), &whole, Threads::NONE).expect("valid planes");
    let [luma, first, second] = &views.auxiliary.planes;
    assert_eq!([luma[0], luma[15 * 16 + 7]], [u(1, 0), u(15, 15)]);
    assert_eq!([first[0], first[7 * 8 + 3]], [u(0, 1), u(12, 15)]);
    assert_eq!([second[0], second[7 * 8 + 3]], [u(2, 1), u(14, 15)]);
}

#[test]
fn the_filter_ignores_small_differences() {
    let size = Size { width: 16, height: 16 };
    // The main view has 128. The three other samples of each block have less by a third of the difference.
    for (others, expected) in [(119, 128), (118, 158), (137, 128), (138, 98), (255, 0), (0, 255)] {
        let mut views = Views::new(size, 0);
        views.main.planes.iter_mut().for_each(|plane| plane.fill(128));
        views.auxiliary.planes.iter_mut().for_each(|plane| plane.fill(others));
        for layout in LAYOUTS {
            let mut planes = [(); 3].map(|()| vec![FILL; 256]);
            let mut dst = write_yuv444(&mut planes, 16);
            let whole = [Rect::whole(size)];
            let filter = ChromaFilter::default();
            avc444_to_yuv444(&views.read(layout), filter, &mut dst, size, &whole, Threads::NONE).expect("valid planes");
            assert_eq!(
                [planes[1][0], planes[1][1], planes[1][16]],
                [expected, others, others],
                "{layout:?}"
            );
            assert_eq!(planes[1], planes[2]);
        }
    }
}

#[test]
fn bad_images_are_refused() {
    let size = Size { width: 20, height: 20 };
    let views = Views::with_noise(size, 0);
    let whole = [Rect::whole(size)];
    let mut bgra = vec![FILL; 80 * 20];
    let mut join = |src: &Avc444<Yuv420<'_>>, size: Size, rects: &[Rect]| {
        let mut dst = PlaneMut {
            data: &mut bgra,
            stride: 80,
        };
        let result = avc444_to_bgra(src, ChromaFilter::Threshold, &mut dst, size, rects, Threads::NONE);
        assert!(result.is_ok() || bgra.iter().all(|&byte| byte == FILL));
        result
    };
    for layout in LAYOUTS {
        let good = views.read(layout);
        let height = if layout == Avc444Layout::V1 { 24 } else { 21 };
        for view in [(24, 32), (32, height), (16, 32), (32, 16)] {
            let view = Size {
                width: view.0,
                height: view.1,
            };
            let expected = Err(ConvertError::InvalidViewSize { view, size });
            assert_eq!(join(&Avc444 { size: view, ..good }, size, &whole), expected);
        }

        let mut short = good;
        short.auxiliary.v.data = &short.auxiliary.v.data[..255];
        let expected = Err(ConvertError::BufferTooSmall {
            plane: PlaneName::AuxiliaryV,
            len: 255,
            required: 256,
        });
        assert_eq!(join(&short, size, &whole), expected);

        let rect = Rect {
            x: 1,
            y: 0,
            width: 20,
            height: 1,
        };
        let expected = Err(ConvertError::RectOutOfBounds { rect, size });
        assert_eq!(join(&good, size, &[whole[0], rect]), expected);
        let rect = Rect { x: usize::MAX, ..rect };
        let expected = Err(ConvertError::RectOutOfBounds { rect, size });
        assert_eq!(join(&good, size, &[rect]), expected);

        assert_eq!(join(&good, Size::default(), &[Rect::default()]), Ok(()));
        assert_eq!(join(&good, size, &[]), Ok(()));
    }

    let bgra = noise(1, 80 * 20);
    let src = Plane {
        data: &bgra,
        stride: 80,
    };
    let mut views = Views::new(size, 0);
    let before = views.clone();
    let mut dst = views.write(Avc444Layout::V1);
    dst.size.width = 16;
    assert!(bgra_to_avc444(src, size, &mut dst, &whole, Threads::NONE).is_err());
    let short = Plane {
        data: &bgra[1..],
        stride: 80,
    };
    assert!(bgra_to_avc444(short, size, &mut views.write(Avc444Layout::V1), &whole, Threads::NONE).is_err());
    assert_eq!(views, before);
}

#[test]
#[ignore = "tries all 16 million colors; run with --release"]
fn all_colors_match_scalar() {
    let size = Size {
        width: 4096,
        height: 4096,
    };
    let bgra: Vec<u8> = (0..1u32 << 24).flat_map(u32::to_le_bytes).collect();
    let src = Plane {
        data: &bgra,
        stride: size.width * 4,
    };
    let mut expected = Views::new(size, 0);
    let mut actual = expected.clone();
    let layout = Avc444Layout::V1;
    scalar::bgra_to_avc444(src, size, &mut expected.write(layout)).expect("valid planes");
    let threads = Threads::new(&on_threads);
    bgra_to_avc444(src, size, &mut actual.write(layout), &[Rect::whole(size)], threads).expect("valid planes");
    assert!(actual == expected);
}
