//! Makes the pictures of an image, and knows where its blocks are in them.

use xmf_color::{
    bgra_to_avc444_blocks, Avc444Block, Avc444Layout, Avc444Mut, ConvertError, Plane, PlaneMut, Rect, Size, Threads,
    Yuv420Mut,
};
use xmf_h264::{EncodeError, Image, ImagePlane, View};

use crate::blocks::{Blocks, BLOCK};
use crate::encoder::{MovedRect, Source};
use crate::picture::{Picture, Planes as PicturePlanes};
use crate::Colors;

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
    /// What the last conversion told about each block of the image.
    blocks: Vec<Avc444Block>,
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
            blocks: Vec::new(),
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

    /// Converts these blocks of the source, for the auxiliary picture only if `has_auxiliary`. Tells for each block of the image,
    /// if it is one of them, what is new. Without the auxiliary picture, it does not tell about details.
    pub(crate) fn write(
        &mut self,
        source: &Source<'_>,
        blocks: &Blocks,
        has_auxiliary: bool,
        threads: Threads<'_>,
    ) -> Result<&[Avc444Block], ConvertError> {
        self.blocks.clear();
        self.blocks
            .extend(blocks.flags().iter().map(|&is_selected| Avc444Block {
                is_selected,
                ..Avc444Block::default()
            }));
        let stride = self.size.width;
        let mut target = Avc444Mut {
            main: Some(target(&mut self.main, stride)),
            auxiliary: self
                .auxiliary
                .as_mut()
                .filter(|_| has_auxiliary)
                .map(|planes| target(planes, stride)),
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
        bgra_to_avc444_blocks(pixels, size, &mut target, &mut self.blocks, threads)?;
        Ok(&self.blocks)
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
