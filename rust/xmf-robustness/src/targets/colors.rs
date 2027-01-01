//! The conversions of colors of parts of a picture, with any sizes, rectangles and buffers.

use std::thread;

use xmf_color::{
    avc444_to_bgra, bgra_to_avc444_changes, bgra_to_yuv420_rects, bgra_to_yuv444_rects, nv12_to_bgra_rects, scalar,
    yuv420_to_bgra_rects, yuv444_to_bgra_rects, Avc444, Avc444Layout, Avc444Mut, ChromaFilter, Nv12, Plane, PlaneMut,
    Rect, Size, Threads, Yuv420, Yuv420Mut, Yuv444, Yuv444Mut,
};

use crate::input::Input;
use crate::Random;

const BYTES_PER_PIXEL: usize = 4;
/// What the buffers have before a conversion.
const FILL: u8 = 0xA5;
const MAX_RECTS: usize = 12;

// Bits of the first byte.
const THREADS: u8 = 1;
/// The layout of the AVC444 views.
const V1: u8 = 1 << 1;
/// Samples that are all near 0 or 255.
const EXTREME: u8 = 1 << 2;
/// A rectangle can be outside the picture.
const ANY_RECTS: u8 = 1 << 3;
/// A buffer is too short.
const SHORT: u8 = 1 << 4;

/// Samples or pixels, whose last row has no padding.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Buffer {
    data: Vec<u8>,
    row: usize,
    stride: usize,
}

impl Buffer {
    fn new(row: usize, rows: usize, padding: usize) -> Self {
        let stride = row + padding;
        Self {
            data: vec![FILL; (stride * rows).saturating_sub(padding)],
            row,
            stride,
        }
    }

    fn fill(mut self, random: &mut Random, is_extreme: bool) -> Self {
        for value in &mut self.data {
            *value = random.byte();
            if is_extreme {
                *value = (*value & 3).wrapping_sub(2);
            }
        }
        self
    }

    fn plane(&self) -> Plane<'_> {
        Plane {
            data: &self.data,
            stride: self.stride,
        }
    }

    fn plane_mut(&mut self) -> PlaneMut<'_> {
        PlaneMut {
            data: &mut self.data,
            stride: self.stride,
        }
    }

    /// The start of the rows, without what is between them.
    fn rows(&self) -> impl Iterator<Item = &[u8]> {
        self.data.chunks(self.stride).map(|row| &row[..self.row])
    }
}

/// A picture with half of the chroma in each direction.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Picture {
    y: Buffer,
    u: Buffer,
    v: Buffer,
}

impl Picture {
    fn new(size: Size, padding: [usize; 3]) -> Self {
        let half = [size.width.div_ceil(2), size.height.div_ceil(2)];
        Self {
            y: Buffer::new(size.width, size.height, padding[0]),
            u: Buffer::new(half[0], half[1], padding[1]),
            v: Buffer::new(half[0], half[1], padding[2]),
        }
    }

    fn fill(self, random: &mut Random, is_extreme: bool) -> Self {
        let Self { y, u, v } = self;
        let [y, u, v] = [y, u, v].map(|plane| plane.fill(random, is_extreme));
        Self { y, u, v }
    }

    fn read(&self) -> Yuv420<'_> {
        Yuv420 {
            y: self.y.plane(),
            u: self.u.plane(),
            v: self.v.plane(),
        }
    }

    fn write(&mut self) -> Yuv420Mut<'_> {
        Yuv420Mut {
            y: self.y.plane_mut(),
            u: self.u.plane_mut(),
            v: self.v.plane_mut(),
        }
    }

    /// U and V in the same plane.
    fn chroma_pairs(&self, padding: usize) -> Buffer {
        let mut pairs = Buffer::new(2 * self.u.row, self.u.rows().count(), padding);
        let stride = pairs.stride;
        for ((pairs, u), v) in pairs.data.chunks_mut(stride).zip(self.u.rows()).zip(self.v.rows()) {
            for ((pair, u), v) in pairs.chunks_exact_mut(2).zip(u).zip(v) {
                pair.copy_from_slice(&[*u, *v]);
            }
        }
        pairs
    }
}

fn on_threads(work: &(dyn Fn() + Sync)) {
    thread::scope(|scope| {
        scope.spawn(work);
        scope.spawn(work);
        work();
    });
}

fn contains(rects: &[Rect], x: usize, y: usize) -> bool {
    let is_in = |start: usize, len: usize, value: usize| (start..start + len).contains(&value);
    rects
        .iter()
        .any(|rect| is_in(rect.x, rect.width, x) && is_in(rect.y, rect.height, y))
}

/// Returns the pixels inside the rectangles, and what was there before for the others.
fn only_rects(pixels: &Buffer, rects: &[Rect]) -> Buffer {
    let mut expected = pixels.clone();
    for (y, row) in expected.data.chunks_mut(pixels.stride).enumerate() {
        for (x, pixel) in row.chunks_mut(BYTES_PER_PIXEL).enumerate() {
            if !contains(rects, x, y) {
                pixel.fill(FILL);
            }
        }
    }
    expected
}

struct Case<'a> {
    size: Size,
    rects: &'a [Rect],
    threads: Threads<'a>,
    /// Whether the rectangles are all inside the picture.
    is_valid: bool,
    pixel_padding: usize,
}

impl Case<'_> {
    /// Checks a conversion to pixels, and what it does when the buffer is too short.
    fn check(&self, expected: &Buffer, convert: impl Fn(&mut PlaneMut<'_>) -> bool) {
        let untouched = Buffer::new(self.size.width * BYTES_PER_PIXEL, self.size.height, self.pixel_padding);
        let mut actual = untouched.clone();
        assert_eq!(convert(&mut actual.plane_mut()), self.is_valid);
        if self.is_valid {
            assert!(
                actual == only_rects(expected, self.rects),
                "{:?} {:?}",
                self.size,
                self.rects
            );
        } else {
            assert!(actual == untouched, "an error must not change anything");
        }
        let mut short = untouched.data.clone();
        short.pop();
        let mut plane = PlaneMut {
            data: &mut short,
            stride: untouched.stride,
        };
        assert!(!convert(&mut plane));
        assert!(short.iter().all(|&value| value == FILL));
    }

    /// Converts parts of a picture with 4:2:0 samples.
    fn check_420(&self, picture: &Picture, uv: &Buffer) {
        let mut expected = Buffer::new(self.size.width * BYTES_PER_PIXEL, self.size.height, self.pixel_padding);
        scalar::yuv420_to_bgra(picture.read(), &mut expected.plane_mut(), self.size).expect("the planes are complete");
        self.check(&expected, |dst| {
            yuv420_to_bgra_rects(picture.read(), dst, self.size, self.rects, self.threads).is_ok()
        });
        let nv12 = Nv12 {
            y: picture.y.plane(),
            uv: uv.plane(),
        };
        self.check(&expected, |dst| {
            nv12_to_bgra_rects(nv12, dst, self.size, self.rects, self.threads).is_ok()
        });
    }

    /// Joins the two views of a picture.
    fn check_views(&self, [main, auxiliary]: &[Picture; 2], view: Size, layout: Avc444Layout) {
        let pairs = [main, auxiliary].map(|picture| picture.chroma_pairs(self.pixel_padding));
        for filter in [ChromaFilter::Threshold, ChromaFilter::Always, ChromaFilter::Off] {
            let planes = Avc444 {
                main: main.read(),
                auxiliary: auxiliary.read(),
                size: view,
                layout,
            };
            let mut expected = Buffer::new(self.size.width * BYTES_PER_PIXEL, self.size.height, self.pixel_padding);
            scalar::avc444_to_bgra(&planes, filter, &mut expected.plane_mut(), self.size).expect("the views are valid");
            self.check(&expected, |dst| {
                avc444_to_bgra(&planes, filter, dst, self.size, self.rects, self.threads).is_ok()
            });
            let pairs = Avc444 {
                main: Nv12 {
                    y: main.y.plane(),
                    uv: pairs[0].plane(),
                },
                auxiliary: Nv12 {
                    y: auxiliary.y.plane(),
                    uv: pairs[1].plane(),
                },
                size: view,
                layout,
            };
            self.check(&expected, |dst| {
                avc444_to_bgra(&pairs, filter, dst, self.size, self.rects, self.threads).is_ok()
            });
        }
    }
}

/// Converts a picture that changed inside the rectangles, after the whole previous one.
fn check_changes(case: &Case<'_>, old: &Buffer, new: &Buffer, view: Size, layout: Avc444Layout) {
    let Case {
        size, rects, threads, ..
    } = *case;
    let padding = [case.pixel_padding; 3];
    let [mut actual, expected] = [old, new].map(|pixels| {
        let mut picture = Picture::new(size, padding);
        scalar::bgra_to_yuv420(pixels.plane(), &mut picture.write(), size).expect("the planes are complete");
        picture
    });
    bgra_to_yuv420_rects(new.plane(), &mut actual.write(), size, rects, threads).expect("the planes are complete");
    assert!(actual == expected, "4:2:0 {size:?} {rects:?}");

    let mut planes = [old, new].map(|pixels| {
        let mut planes = [(); 3].map(|()| Buffer::new(size.width, size.height, case.pixel_padding));
        scalar::bgra_to_yuv444(pixels.plane(), &mut yuv444_mut(&mut planes), size).expect("the planes are complete");
        planes
    });
    let [actual, expected] = &mut planes;
    bgra_to_yuv444_rects(new.plane(), &mut yuv444_mut(actual), size, rects, threads).expect("the planes are complete");
    assert!(actual == expected, "4:4:4 {size:?} {rects:?}");
    let [y, u, v] = expected;
    let [y, u, v] = [y, u, v].map(|plane| plane.plane());
    let mut pixels = Buffer::new(size.width * BYTES_PER_PIXEL, size.height, case.pixel_padding);
    scalar::yuv444_to_bgra(Yuv444 { y, u, v }, &mut pixels.plane_mut(), size).expect("the planes are complete");
    case.check(&pixels, |dst| {
        yuv444_to_bgra_rects(Yuv444 { y, u, v }, dst, size, rects, threads).is_ok()
    });

    let [before, expected] = [old, new].map(|pixels| {
        let mut views = [Picture::new(view, padding), Picture::new(view, padding)];
        scalar::bgra_to_avc444(pixels.plane(), size, &mut views_mut(&mut views, view, layout)).expect("valid views");
        views
    });
    let mut actual = before.clone();
    let mut planes = views_mut(&mut actual, view, layout);
    let changes = bgra_to_avc444_changes(new.plane(), size, &mut planes, rects, threads).expect("valid views");
    assert!(actual == expected, "{layout:?} {size:?} {rects:?}");
    assert_eq!(changes.len(), rects.len());
    assert_eq!(changes.iter().any(|change| change.main), before[0] != expected[0]);
    assert_eq!(changes.iter().any(|change| change.auxiliary), before[1] != expected[1]);
}

fn yuv444_mut(planes: &mut [Buffer; 3]) -> Yuv444Mut<'_> {
    let [y, u, v] = planes;
    Yuv444Mut {
        y: y.plane_mut(),
        u: u.plane_mut(),
        v: v.plane_mut(),
    }
}

fn views_mut(views: &mut [Picture; 2], size: Size, layout: Avc444Layout) -> Avc444Mut<'_> {
    let [main, auxiliary] = views;
    Avc444Mut {
        main: Some(main.write()),
        auxiliary: Some(auxiliary.write()),
        size,
        layout,
    }
}

pub(super) fn colors(data: &[u8]) {
    let mut input = Input(data);
    let options = input.byte();
    let size = Size {
        width: 1 + input.below(200),
        height: 1 + input.below(80),
    };
    let pixel_padding = usize::from(input.byte());
    let layout = if options & V1 != 0 {
        Avc444Layout::V1
    } else {
        Avc444Layout::V2
    };
    let mut random = Random::new(input.u16().into());
    let mut rects = Vec::new();
    while !input.0.is_empty() && rects.len() < MAX_RECTS {
        let rect = if options & ANY_RECTS != 0 && input.byte() > 250 {
            // Sums can be too large.
            let [x, y, width, height] = [(); 4].map(|()| match input.byte() {
                255 => usize::MAX - usize::from(input.byte()),
                value => value.into(),
            });
            Rect { x, y, width, height }
        } else {
            let (x, y) = (input.below(size.width), input.below(size.height));
            Rect {
                x,
                y,
                width: input.below(size.width - x + 1),
                height: input.below(size.height - y + 1),
            }
        };
        rects.push(rect);
    }
    let is_inside = |start: usize, len: usize, end: usize| start.checked_add(len).is_some_and(|last| last <= end);
    let is_valid = rects
        .iter()
        .all(|rect| is_inside(rect.x, rect.width, size.width) && is_inside(rect.y, rect.height, size.height));
    let threads = if options & THREADS != 0 && is_valid {
        // Small areas stay on one thread. The result is the same when they are converted several times.
        let pixels: usize = rects.iter().map(|rect| rect.width * rect.height).sum();
        if pixels > 0 {
            let once = rects.clone();
            rects.extend(
                once.into_iter()
                    .cycle()
                    .take(rects.len() * ((128 << 10) / pixels).min(500)),
            );
        }
        Threads::new(&on_threads)
    } else {
        Threads::NONE
    };
    let case = Case {
        size,
        rects: &rects,
        threads,
        is_valid,
        pixel_padding,
    };

    let is_extreme = options & EXTREME != 0;
    let padding = [(); 3].map(|()| random.below(20));
    let mut picture = Picture::new(size, padding).fill(&mut random, is_extreme);
    case.check_420(&picture, &picture.chroma_pairs(padding[0]));
    // V2 needs no more rows than the picture has.
    let view = Size {
        width: size.width.next_multiple_of(16),
        height: size
            .height
            .next_multiple_of(if layout == Avc444Layout::V1 { 16 } else { 2 }),
    };
    let views = [(); 2].map(|()| Picture::new(view, padding).fill(&mut random, is_extreme));
    case.check_views(&views, view, layout);

    if is_valid {
        let view = Size {
            height: size.height.next_multiple_of(16),
            ..view
        };
        let old = Buffer::new(size.width * BYTES_PER_PIXEL, size.height, pixel_padding).fill(&mut random, is_extreme);
        let other = old.clone().fill(&mut random, is_extreme);
        let mut new = old.clone();
        for (y, (row, other)) in new
            .data
            .chunks_mut(old.stride)
            .zip(other.data.chunks(old.stride))
            .enumerate()
        {
            let pixels = row
                .chunks_exact_mut(BYTES_PER_PIXEL)
                .zip(other.chunks_exact(BYTES_PER_PIXEL));
            for (_, (pixel, other)) in pixels.enumerate().filter(|(x, _)| contains(&rects, *x, y)) {
                pixel.copy_from_slice(other);
            }
        }
        check_changes(&case, &old, &new, view, layout);
    }
    if options & SHORT != 0 {
        let planes = [&mut picture.y, &mut picture.u, &mut picture.v];
        planes[random.below(3)].data.pop();
        let mut pixels = Buffer::new(size.width * BYTES_PER_PIXEL, size.height, pixel_padding);
        let before = pixels.clone();
        yuv420_to_bgra_rects(picture.read(), &mut pixels.plane_mut(), size, &rects, threads)
            .expect_err("a plane is too short");
        assert!(pixels == before);
    }
}
