//! Finds what the U and V of the main picture of 4:4:4 are.

use xmf_color::{Avc444Layout, Rect};

use crate::picture::Picture;

/// A sample of the main view is only replaced by the exact one if they are at least this far apart. Otherwise the
/// difference can come from the compression.
const THRESHOLD: i32 = 30;

/// How far outside of the possible values a computed sample is, when the main view cannot have averages. The compression
/// alone rarely does this.
const IMPOSSIBLE: i32 = 32;
/// About how many blocks of 2x2 pixels are checked for [`Fit`].
const CHECKED_BLOCKS: usize = 32_768;

const MACROBLOCK: usize = 16;

/// How well the views fit together if the main one has averages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Fit {
    /// Samples that the auxiliary view changes.
    pub(crate) changed: u32,
    /// Those that would get an impossible value.
    pub(crate) impossible: u32,
}

/// U and V in the planes of a picture.
const CHANNELS: [usize; 2] = [0, 1];

/// Both views, with the same size, which is the one before the cropping.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Views<'a> {
    pub(crate) main: Picture<'a>,
    pub(crate) auxiliary: Picture<'a>,
    pub(crate) layout: Avc444Layout,
}

impl Views<'_> {
    /// Checks some of the blocks in these parts, which must be inside the views.
    pub(crate) fn fit(&self, rects: &[Rect]) -> Fit {
        let blocks = rects.iter().map(|rect| rect.width * rect.height / 4);
        let step = blocks.fold(0, usize::saturating_add) / CHECKED_BLOCKS + 1;
        let mut fit = Fit::default();
        let mut skipped = 0;
        for rect in rects {
            let rows = (rect.y.next_multiple_of(2)..rect.y + rect.height).step_by(2);
            for y in rows {
                let columns = rect.x.next_multiple_of(2) + 2 * skipped..rect.x + rect.width;
                let mut checked = 0;
                for x in columns.clone().step_by(2 * step) {
                    checked += 1;
                    for channel in CHANNELS {
                        let average = self.average(channel, x, y);
                        let exact = self.exact(channel, x, y);
                        fit.changed += u32::from((exact - average).abs() >= THRESHOLD);
                        fit.impossible += u32::from(!(-IMPOSSIBLE..=255 + IMPOSSIBLE).contains(&exact));
                    }
                }
                // The next row continues where this one ended, so that the blocks are not always in the same columns.
                skipped = (skipped + checked * step).saturating_sub(rect.width / 2) % step;
            }
        }
        fit
    }

    /// U or V of the main view.
    fn average(&self, channel: usize, x: usize, y: usize) -> i32 {
        i32::from(self.main.chroma(channel, x / 2, y / 2))
    }

    /// U or V of the first pixel of a block: the main view has the average of the four pixels, and the auxiliary view the
    /// three others.
    fn exact(&self, channel: usize, x: usize, y: usize) -> i32 {
        let others = [(1, 0), (0, 1), (1, 1)];
        let others = others.map(|(right, down)| i32::from(self.sent(channel, x + right, y + down)));
        4 * self.average(channel, x, y) - others.iter().sum::<i32>()
    }

    /// U or V of a pixel with an odd coordinate, which the auxiliary view has.
    fn sent(&self, channel: usize, x: usize, y: usize) -> u8 {
        let luma = |x: usize, y: usize| {
            let plane = self.auxiliary.luma();
            plane.data[y * plane.stride + x]
        };
        let half = channel * self.auxiliary.width / 2;
        match self.layout {
            Avc444Layout::V1 if y % 2 == 1 => {
                let first = y / MACROBLOCK * MACROBLOCK + channel * MACROBLOCK / 2;
                luma(x, first + y % MACROBLOCK / 2)
            }
            Avc444Layout::V1 => self.auxiliary.chroma(channel, x / 2, y / 2),
            Avc444Layout::V2 if x % 2 == 1 => luma(half + x / 2, y),
            // The first plane has the columns 0, 4, 8 and so on, and the second one the columns 2, 6, 10.
            Avc444Layout::V2 => self.auxiliary.chroma(x % 4 / 2, half / 2 + x / 4, y / 2),
        }
    }
}

/// `xmf-color` draws the views. This does it sample by sample.
#[cfg(test)]
#[allow(clippy::unwrap_used)] // A panic is how a test fails.
mod tests {
    use xmf_color::{
        avc444_to_bgra, bgra_to_avc444_changes, yuv444_row_to_bgra, Avc444, Avc444Mut, ChromaFilter, Plane, PlaneMut,
        Size, Threads, Yuv420, Yuv420Mut,
    };

    use super::*;
    use crate::picture::Planes;

    const LAYOUTS: [Avc444Layout; 2] = [Avc444Layout::V1, Avc444Layout::V2];

    /// U or V of a pixel, if the main view has averages.
    fn full(views: &Views<'_>, channel: usize, x: usize, y: usize) -> u8 {
        if x % 2 == 1 || y % 2 == 1 {
            return views.sent(channel, x, y);
        }
        let average = views.average(channel, x, y);
        let exact = views.exact(channel, x, y).clamp(0, 255);
        let is_far = (exact - average).abs() >= THRESHOLD;
        u8::try_from(if is_far { exact } else { average }).unwrap()
    }

    fn target([y, u, v]: [&mut Vec<u8>; 3], width: usize) -> Yuv420Mut<'_> {
        let plane = |data, stride| PlaneMut { data, stride };
        Yuv420Mut {
            y: plane(y, width),
            u: plane(u, width / 2),
            v: plane(v, width / 2),
        }
    }

    fn noise(seed: u32, len: usize) -> Vec<u8> {
        let mut state = seed;
        let bytes = core::iter::repeat_with(|| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16).to_le_bytes()[0]
        });
        bytes.take(len).collect()
    }

    #[test]
    fn the_fast_functions_draw_the_same() {
        let (width, height) = (96, 48);
        let size = Size { width, height };
        for (seed, layout) in (1..9).flat_map(|seed| LAYOUTS.map(|layout| (seed, layout))) {
            let planes = [0, 1u32].map(|view| {
                let plane = |i, len, stride| (noise(seed * 8 + view * 4 + i, len), stride);
                let (luma, chroma) = (width * height, width * height / 4);
                [
                    plane(0, luma, width),
                    plane(1, chroma, width / 2),
                    plane(2, chroma, width / 2),
                ]
            });
            let [main, auxiliary] = [0, 1].map(|view| {
                let planes: &[_; 3] = &planes[view];
                [0, 1, 2].map(|i| Plane {
                    data: &planes[i].0,
                    stride: planes[i].1,
                })
            });
            let [views_main, views_auxiliary] = [main, auxiliary].map(|planes| Picture {
                planes: Planes::I420(planes),
                width,
                height,
            });
            let views = Views {
                main: views_main,
                auxiliary: views_auxiliary,
                layout,
            };
            let yuv420 = |[y, u, v]: [_; 3]| Yuv420 { y, u, v };
            let both = Avc444 {
                main: yuv420(main),
                auxiliary: yuv420(auxiliary),
                size,
                layout,
            };
            let mut drawn = vec![0; width * height * 4];
            let mut target = PlaneMut {
                data: &mut drawn,
                stride: width * 4,
            };
            let whole = [Rect::whole(size)];
            avc444_to_bgra(&both, ChromaFilter::Threshold, &mut target, size, &whole, Threads::NONE).unwrap();
            for (y, row) in drawn.chunks(width * 4).enumerate() {
                let chroma = CHANNELS.map(|channel| {
                    let row = (0..width).map(|x| full(&views, channel, x, y));
                    row.collect::<Vec<_>>()
                });
                let luma = &main[0].data[y * width..][..width];
                let mut expected = vec![0; width * 4];
                yuv444_row_to_bgra(luma, &chroma[0], &chroma[1], &mut expected).unwrap();
                assert!(row == expected, "{layout:?} row {y}");
            }
        }
    }

    /// Each sample is where this module looks for it.
    #[test]
    fn the_encoder_puts_the_samples_in_the_same_places() {
        let (width, height) = (64, 32);
        let size = Size { width, height };
        let pixels = noise(5, width * height * 4);
        let source = Plane {
            data: &pixels,
            stride: width * 4,
        };
        for layout in LAYOUTS {
            let mut planes = [0; 6].map(|_: u8| vec![0; width * height]);
            let [a, b, c, d, e, f] = &mut planes;
            let mut both = Avc444Mut {
                main: Some(target([a, b, c], width)),
                auxiliary: Some(target([d, e, f], width)),
                size,
                layout,
            };
            let whole = [Rect::whole(size)];
            let changes = bgra_to_avc444_changes(source, size, &mut both, &whole, Threads::NONE).unwrap();
            assert!(changes[0].main && changes[0].auxiliary);

            let plane = |i: usize| Plane {
                data: &planes[i],
                stride: if i % 3 == 0 { width } else { width / 2 },
            };
            let picture = |planes: [usize; 3]| Picture {
                planes: Planes::I420(planes.map(plane)),
                width,
                height,
            };
            let views = Views {
                main: picture([0, 1, 2]),
                auxiliary: picture([3, 4, 5]),
                layout,
            };
            let (mut luma, mut u, mut v) = (vec![0; width], vec![0; width], vec![0; width]);
            for y in 0..height {
                let row = &pixels[y * width * 4..][..width * 4];
                xmf_color::bgra_row_to_yuv444(row, &mut luma, &mut u, &mut v).unwrap();
                for x in (0..width).filter(|x| x % 2 + y % 2 > 0) {
                    let sent = CHANNELS.map(|channel| views.sent(channel, x, y));
                    assert_eq!(sent, [u[x], v[x]], "{layout:?} at {x}, {y}");
                }
            }
        }
    }
}
