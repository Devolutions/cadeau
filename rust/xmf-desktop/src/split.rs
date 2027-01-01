//! Makes the pictures of an image, and knows where its blocks are in them.

use xmf_color::{
    bgra_to_avc444_changes, Avc444Changes, Avc444Layout, Avc444Mut, ConvertError, Plane, PlaneMut, Rect, Size, Threads,
    Yuv420Mut,
};
use xmf_h264::{EncodeError, Image, ImagePlane, View};

use crate::blocks::{Blocks, BLOCK};
use crate::encoder::{MovedRect, Source};
use crate::picture::{Picture, Planes as PicturePlanes};
use crate::Colors;

const HALF: usize = BLOCK / 2;

/// Largest difference between a sample and the average of its block that nobody sees.
const SAME: u8 = 1;

/// Y, U and V of a 4:2:0 picture, without bytes between the rows.
type Planes = [Vec<u8>; 3];

/// The pictures of an image.
#[derive(Debug, Clone)]
pub(crate) struct Split {
    /// Size of each picture, in whole blocks.
    size: Size,
    /// What the encoder gets of it.
    encoded: Size,
    layout: Avc444Layout,
    main: Planes,
    auxiliary: Option<Planes>,
}

impl Split {
    /// Both sizes of `size` must be multiples of 16, and those of `encoded` even and not larger.
    pub(crate) fn new(colors: Colors, size: Size, encoded: Size) -> Self {
        let Size { width, height } = size;
        let planes = || [width * height, width * height / 4, width * height / 4].map(|len| vec![0; len]);
        Self {
            size,
            encoded,
            layout: colors.layout().unwrap_or(Avc444Layout::V1),
            main: planes(),
            auxiliary: colors.layout().map(|_| planes()),
        }
    }

    /// The picture of a view. Without an auxiliary one, it is always the main one.
    pub(crate) fn image(&self, view: View) -> Result<Image<'_>, EncodeError> {
        let [y, u, v] = match (view, &self.auxiliary) {
            (View::Auxiliary, Some(planes)) => planes,
            _ => &self.main,
        };
        let plane = |data, stride| ImagePlane { data, stride };
        let size = |len| u32::try_from(len).unwrap_or(u32::MAX);
        let width = self.size.width;
        let planes = [plane(y, width), plane(u, width / 2), plane(v, width / 2)];
        Image::new(size(self.encoded.width), size(self.encoded.height), planes)
    }

    /// Copies a complete picture that is not empty or larger than the one of the encoder. The edges are repeated.
    pub(crate) fn copy(&mut self, view: View, picture: &Picture<'_>) {
        let (stride, planes) = (self.size.width, self.auxiliary.as_mut());
        let planes = match (view, planes) {
            (View::Auxiliary, Some(planes)) => planes,
            _ => &mut self.main,
        };
        let [y, u, v] = planes;
        copy_plane(y, stride, &picture.luma(), [picture.width, picture.height], None);
        let size = [picture.width.div_ceil(2), picture.height.div_ceil(2)];
        let chroma = match &picture.planes {
            PicturePlanes::I420([_, from_u, from_v]) => [(from_u, None), (from_v, None)],
            PicturePlanes::Nv12([_, uv]) => [(uv, Some(0)), (uv, Some(1))],
        };
        for (to, (from, channel)) in [u, v].into_iter().zip(chroma) {
            copy_plane(to, stride / 2, from, size, channel);
        }
    }

    /// Adds the blocks of the auxiliary picture that have the colors of a block of the image.
    pub(crate) fn add_to_auxiliary(&self, [column, row]: [usize; 2], blocks: &mut Blocks) {
        for column in self.auxiliary_columns(column) {
            blocks.set(column, row, true);
        }
    }

    /// Whether the auxiliary picture has some colors of a block of the image in `blocks`.
    pub(crate) fn is_in_auxiliary(&self, [column, row]: [usize; 2], blocks: &Blocks) -> bool {
        self.auxiliary_columns(column)
            .iter()
            .any(|&column| blocks.contains(column, row))
    }

    fn auxiliary_columns(&self, column: usize) -> [usize; 2] {
        match self.layout {
            Avc444Layout::V1 => [column; 2],
            // U is in the left half, and V in the right one. The width is a multiple of two blocks.
            Avc444Layout::V2 => [0, self.size.width / 2 / BLOCK].map(|half| half + column / 2),
        }
    }

    /// Where the colors of a moved part are in the auxiliary picture, if they move there as one piece.
    pub(crate) fn moved_in_auxiliary(&self, moved: &MovedRect) -> Vec<MovedRect> {
        let ([from_x, from_y], to) = (moved.from, moved.to);
        match self.layout {
            Avc444Layout::V1 if from_y % BLOCK == to.y % BLOCK => vec![*moved],
            Avc444Layout::V2 if from_x % 2 == to.x % 2 => {
                let halves = [0, self.size.width / 2].map(|half| MovedRect {
                    from: [half + from_x / 2, from_y],
                    to: Rect {
                        x: half + to.x / 2,
                        width: to.width / 2,
                        ..to
                    },
                });
                // A half must not reach the other one.
                let fits = |x: usize| x.saturating_add(to.width) <= self.size.width;
                if fits(from_x) && fits(to.x) {
                    halves.to_vec()
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    /// Converts these parts of the source. Tells for each one which pictures have new samples.
    ///
    /// The parts start at multiples of 16, and end at such multiples or at the edges of the source.
    pub(crate) fn write(
        &mut self,
        source: &Source<'_>,
        parts: &[Rect],
        threads: Threads<'_>,
    ) -> Result<Vec<Avc444Changes>, ConvertError> {
        let stride = self.size.width;
        let mut target = Avc444Mut {
            main: Some(target(&mut self.main, stride)),
            auxiliary: self.auxiliary.as_mut().map(|planes| target(planes, stride)),
            size: self.size,
            layout: self.layout,
        };
        let pixels = Plane {
            data: source.data,
            stride: source.stride,
        };
        let size = Size {
            width: source.width,
            height: source.height,
        };
        bgra_to_avc444_changes(pixels, size, &mut target, parts, threads)
    }

    /// Whether the main picture alone would show a block of 16x16 pixels with other colors.
    ///
    /// The auxiliary picture does not have the first of 2x2 pixels. But if the others have the color of the average, so does this
    /// one.
    pub(crate) fn has_details(&self, column: usize, row: usize) -> bool {
        let Some(auxiliary) = &self.auxiliary else {
            return false;
        };
        let (width, x, y) = (self.size.width, column * BLOCK, row * BLOCK);
        let half_row = |plane: &'_ Vec<u8>, x: usize, y: usize| -> [u8; HALF] {
            let samples = &plane[y * width / 2 + x..][..HALF];
            samples.try_into().expect("it has this length")
        };
        let mut differs = false;
        for channel in 0..2 {
            for i in 0..HALF {
                let average = half_row(&self.main[1 + channel], x / 2, y / 2 + i);
                match self.layout {
                    Avc444Layout::V1 => {
                        let odd_row = &auxiliary[0][(y + channel * HALF + i) * width + x..][..BLOCK];
                        let odd_column = half_row(&auxiliary[1 + channel], x / 2, y / 2 + i);
                        for ((pair, average), odd) in odd_row.chunks_exact(2).zip(average).zip(odd_column) {
                            differs |= pair[0].abs_diff(average) > SAME;
                            differs |= pair[1].abs_diff(average) > SAME;
                            differs |= odd.abs_diff(average) > SAME;
                        }
                    }
                    Avc444Layout::V2 => {
                        for odd in 0..2 {
                            let start = (y + 2 * i + odd) * width + channel * width / 2 + x / 2;
                            let samples = &auxiliary[0][start..][..HALF];
                            for (sample, average) in samples.iter().zip(average) {
                                differs |= sample.abs_diff(average) > SAME;
                            }
                            // The even columns of the odd rows. Each plane has every second one.
                            let start = (y / 2 + i) * width / 2 + channel * width / 4 + x / 4;
                            let samples = &auxiliary[1 + odd][start..][..HALF / 2];
                            for (sample, average) in samples.iter().zip(average.chunks_exact(2)) {
                                differs |= sample.abs_diff(average[odd]) > SAME;
                            }
                        }
                    }
                }
            }
        }
        differs
    }
}

fn target(planes: &mut Planes, stride: usize) -> Yuv420Mut<'_> {
    let [y, u, v] = planes;
    Yuv420Mut {
        y: PlaneMut { data: y, stride },
        u: PlaneMut {
            data: u,
            stride: stride / 2,
        },
        v: PlaneMut {
            data: v,
            stride: stride / 2,
        },
    }
}

/// Copies a plane of this number of samples and rows, and repeats its last column and row up to the edges of `to`.
///
/// `channel` says which one to take if the samples of U and V are in turn.
fn copy_plane(to: &mut [u8], stride: usize, from: &Plane<'_>, [width, height]: [usize; 2], channel: Option<usize>) {
    let (copied, below) = to.split_at_mut(height * stride);
    for (to, from) in copied.chunks_exact_mut(stride).zip(from.data.chunks(from.stride)) {
        let (to, edge) = to.split_at_mut(width);
        match channel {
            None => to.copy_from_slice(&from[..width]),
            Some(channel) => {
                for (to, pair) in to.iter_mut().zip(from.chunks_exact(2)) {
                    *to = pair[channel];
                }
            }
        }
        edge.fill(to[width - 1]);
    }
    let last = &copied[(height - 1) * stride..];
    for row in below.chunks_exact_mut(stride) {
        row.copy_from_slice(last);
    }
}
