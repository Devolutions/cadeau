//! The two 4:2:0 pictures that the Remote Desktop Protocol uses for a 4:4:4 picture in H.264.
//!
//! The main view is an ordinary 4:2:0 picture. The auxiliary view has the samples of U and V that are missing in it, in one
//! of two layouts. MS-RDPEGFX has them in its sections 3.3.8.3.2 and 3.3.8.3.3.

use crate::error::{ConvertError, PlaneName};
use crate::plane::{check_plane, Size, Yuv420, Yuv420Mut};

mod join;
mod split;

pub use join::{avc444_to_bgra, avc444_to_yuv444};
pub use split::{bgra_to_avc444, bgra_to_avc444_changes, Avc444Changes};

/// Where the auxiliary view has the samples of U and V.
///
/// Both layouts have the odd columns and the odd rows. The main view has the average of each 2x2 block instead of the
/// sample that is left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Avc444Layout {
    /// The one of `RFX_AVC444_BITMAP_STREAM`: the luma has the odd rows, with 8 rows of U and 8 rows of V in turn. The
    /// chroma planes have the odd columns of the other rows.
    V1,
    /// The one of `RFX_AVC444V2_BITMAP_STREAM`: each plane has U in its left half, and V in its right half. The luma has
    /// the odd columns. The chroma planes have what is left of the odd rows.
    V2,
}

/// How to get the sample of U and V that the main view only has in an average.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ChromaFilter {
    /// Computes the sample, but keeps the average if the difference is at most 30, which could come from the compression.
    /// MS-RDPEGFX recommends it.
    #[default]
    Threshold,
    /// Always computes the sample. This is only right if the compression loses little.
    Always,
    /// Keeps what the main view has, for a server that sends a sample there, and not an average.
    Off,
}

impl ChromaFilter {
    /// The sample is only used if it is further than this from the average.
    pub(crate) fn threshold(self) -> i16 {
        match self {
            Self::Threshold => 30,
            Self::Always => -1,
            Self::Off => i16::MAX,
        }
    }
}

/// Both views of a picture, to read.
#[derive(Debug, Clone, Copy)]
pub struct Avc444<'a> {
    /// The 4:2:0 picture.
    pub main: Yuv420<'a>,
    /// The picture with the rest of the chroma.
    pub auxiliary: Yuv420<'a>,
    /// Size of each view, before any cropping. It is a multiple of 16, and can be larger than the frame.
    pub size: Size,
    /// The meaning of the auxiliary view.
    pub layout: Avc444Layout,
}

/// Views of a picture, to write.
#[derive(Debug)]
pub struct Avc444Mut<'a> {
    /// The 4:2:0 picture, or none to leave it as it is.
    pub main: Option<Yuv420Mut<'a>>,
    /// The picture with the rest of the chroma, or none to leave it as it is.
    pub auxiliary: Option<Yuv420Mut<'a>>,
    /// Size of each view. It is a multiple of 16, and can be larger than the frame.
    pub size: Size,
    /// The meaning of the auxiliary view.
    pub layout: Avc444Layout,
}

impl Avc444Mut<'_> {
    /// Checks that the views have room for all the samples of a frame.
    pub(crate) fn check(&self, size: Size) -> Result<(), ConvertError> {
        check_view_size(self.size, size)?;
        for (view, names) in [(&self.main, MAIN), (&self.auxiliary, AUXILIARY)] {
            if let Some(Yuv420Mut { y, u, v }) = view {
                check_view(
                    [y, u, v].map(|plane| (plane.data.len(), plane.stride)),
                    names,
                    self.size,
                )?;
            }
        }
        Ok(())
    }
}

impl Avc444<'_> {
    /// Checks that the views have all the samples of a frame.
    pub(crate) fn check(&self, size: Size) -> Result<(), ConvertError> {
        check_view_size(self.size, size)?;
        for (view, names) in [(&self.main, MAIN), (&self.auxiliary, AUXILIARY)] {
            let planes = [view.y, view.u, view.v].map(|plane| (plane.data.len(), plane.stride));
            check_view(planes, names, self.size)?;
        }
        Ok(())
    }
}

const MAIN: [PlaneName; 3] = [PlaneName::Y, PlaneName::U, PlaneName::V];
const AUXILIARY: [PlaneName; 3] = [PlaneName::AuxiliaryY, PlaneName::AuxiliaryU, PlaneName::AuxiliaryV];

fn check_view_size(view: Size, size: Size) -> Result<(), ConvertError> {
    let is_valid = |view: usize, frame: usize| view % 16 == 0 && view >= frame;
    if is_valid(view.width, size.width) && is_valid(view.height, size.height) {
        Ok(())
    } else {
        Err(ConvertError::InvalidViewSize { view, size })
    }
}

/// `planes` has the length and the stride of Y, U and V.
fn check_view(planes: [(usize, usize); 3], names: [PlaneName; 3], size: Size) -> Result<(), ConvertError> {
    if size.is_empty() {
        return Ok(());
    }
    let sizes = [1, 2, 2].map(|divisor| (size.width / divisor, size.height / divisor));
    for ((name, plane), (row, rows)) in names.into_iter().zip(planes).zip(sizes) {
        check_plane(name, plane, row, rows, size)?;
    }
    Ok(())
}
