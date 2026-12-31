//! Draws the pictures: MS-RDPEGFX, 3.3.8.3.
//!
//! This follows the specification sample by sample.

use xmf_color::{yuv444_row_to_bgra, Rect};
use xmf_h264::{Frame, Plane};

use crate::client::Surface;

/// A sample of the main view is only replaced by the exact one if they are at least this far apart. Otherwise the
/// difference can come from the compression.
const THRESHOLD: i32 = 30;

/// How far outside of the possible values a computed sample is, when the main view cannot have averages. The compression
/// alone rarely does this.
const IMPOSSIBLE: i32 = 32;
/// About how many blocks of 2x2 pixels are checked for [`Fit`].
const CHECKED_BLOCKS: usize = 32_768;

const BYTES_PER_PIXEL: usize = 4;
const MACROBLOCK: usize = 16;

/// Where the auxiliary view has the samples of U and V.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layout {
    /// Rows of U and V alternate every 8 rows of Y.
    V1,
    /// U is in the left half of each plane, and V in the right one.
    V2,
}

/// What U and V of the main view are. Both are 4:2:0, but only averages allow to compute the first sample of a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MainSample {
    /// The average of 2x2 pixels, as in the specification.
    Average,
    /// The first one of these pixels.
    First,
}

/// The auxiliary view, and how it completes the main one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Auxiliary<'a> {
    pub(crate) frame: &'a Frame,
    pub(crate) layout: Layout,
    pub(crate) main_sample: MainSample,
}

/// How well the views fit together if the main one has averages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Fit {
    /// Samples that the auxiliary view changes.
    pub(crate) changed: u32,
    /// Those that would get an impossible value.
    pub(crate) impossible: u32,
}

/// U or V.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Channel {
    U,
    V,
}

/// Draws a part of the main view, with the chroma of the auxiliary view if there is one.
///
/// The part must be inside the surface and the frames, which must have the same size.
pub(crate) fn draw(main: &Frame, auxiliary: Option<Auxiliary<'_>>, surface: &mut Surface<'_>, rect: Rect) {
    let planes = main.planes();
    let auxiliary = auxiliary.map(|auxiliary| (auxiliary.frame.planes(), auxiliary));
    let mut chroma = [vec![0; rect.width], vec![0; rect.width]];
    for row in rect.y..rect.y + rect.height {
        for (samples, channel) in chroma.iter_mut().zip([Channel::U, Channel::V]) {
            let average = if channel == Channel::U { planes[1] } else { planes[2] };
            for (sample, x) in samples.iter_mut().zip(rect.x..) {
                *sample = match &auxiliary {
                    None => at(average, x / 2, row / 2),
                    Some((_, Auxiliary { main_sample, .. }))
                        if is_first(x, row) && *main_sample == MainSample::First =>
                    {
                        at(average, x / 2, row / 2)
                    }
                    Some((auxiliary, Auxiliary { layout, .. })) => {
                        full_chroma(average, auxiliary, *layout, channel, x, row)
                    }
                };
            }
        }
        let luma = &planes[0].data()[row * planes[0].stride() + rect.x..][..rect.width];
        let start = row * surface.stride + rect.x * BYTES_PER_PIXEL;
        let pixels = &mut surface.data[start..start + rect.width * BYTES_PER_PIXEL];
        yuv444_row_to_bgra(luma, &chroma[0], &chroma[1], pixels).expect("the rows have the same width");
    }
}

fn at(plane: Plane<'_>, x: usize, y: usize) -> u8 {
    plane.data()[y * plane.stride() + x]
}

/// Checks some of the blocks in these parts, which must be inside both frames.
pub(crate) fn fit(main: &Frame, auxiliary: &Frame, layout: Layout, rects: &[Rect]) -> Fit {
    let blocks = rects.iter().map(|rect| rect.width * rect.height / 4);
    let step = blocks.fold(0, usize::saturating_add) / CHECKED_BLOCKS + 1;
    let (main, auxiliary) = (main.planes(), auxiliary.planes());
    let mut fit = Fit::default();
    let mut skipped = 0;
    for rect in rects {
        let rows = (rect.y.next_multiple_of(2)..rect.y + rect.height).step_by(2);
        for y in rows {
            let columns = rect.x.next_multiple_of(2) + 2 * skipped..rect.x + rect.width;
            let mut checked = 0;
            for x in columns.clone().step_by(2 * step) {
                checked += 1;
                for (channel, average) in [(Channel::U, main[1]), (Channel::V, main[2])] {
                    let average = i32::from(at(average, x / 2, y / 2));
                    let exact = exact_chroma(average, &auxiliary, layout, channel, x, y);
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

fn is_first(x: usize, y: usize) -> bool {
    x % 2 == 0 && y % 2 == 0
}

/// U or V of a pixel, if the main view has averages.
fn full_chroma(
    average: Plane<'_>,
    auxiliary: &[Plane<'_>; 3],
    layout: Layout,
    channel: Channel,
    x: usize,
    y: usize,
) -> u8 {
    if !is_first(x, y) {
        return sent_chroma(auxiliary, layout, channel, x, y);
    }
    let average = i32::from(at(average, x / 2, y / 2));
    let exact = exact_chroma(average, auxiliary, layout, channel, x, y).clamp(0, 255);
    let sample = if (exact - average).abs() < THRESHOLD {
        average
    } else {
        exact
    };
    u8::try_from(sample).expect("both values have 8 bits")
}

/// U or V of the first pixel of a block: the main view has the average of the four pixels, and the auxiliary view the
/// three others.
fn exact_chroma(average: i32, auxiliary: &[Plane<'_>; 3], layout: Layout, channel: Channel, x: usize, y: usize) -> i32 {
    let others = [(1, 0), (0, 1), (1, 1)];
    let others = others.map(|(right, down)| i32::from(sent_chroma(auxiliary, layout, channel, x + right, y + down)));
    4 * average - others.iter().sum::<i32>()
}

/// U or V of a pixel with an odd coordinate, which the auxiliary view has.
fn sent_chroma(auxiliary: &[Plane<'_>; 3], layout: Layout, channel: Channel, x: usize, y: usize) -> u8 {
    let [luma, u, v] = *auxiliary;
    match layout {
        Layout::V1 if y % 2 == 1 => {
            let half = if channel == Channel::U { 0 } else { MACROBLOCK / 2 };
            at(luma, x, y / MACROBLOCK * MACROBLOCK + half + y % MACROBLOCK / 2)
        }
        Layout::V1 => at(if channel == Channel::U { u } else { v }, x / 2, y / 2),
        Layout::V2 => {
            let (plane, x, y) = match (x % 2, x % 4) {
                (1, _) => (luma, x / 2, y),
                (_, 0) => (u, x / 4, y / 2),
                _ => (v, x / 4, y / 2),
            };
            let half = if channel == Channel::U {
                0
            } else {
                plane.width() as usize / 2
            };
            at(plane, half + x, y)
        }
    }
}
