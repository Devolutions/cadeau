use std::sync::Arc;

use super::samples::{with_planes, ChromaFormat, Planes, Sample};
use super::sets::{ColorInfo, SampleFormat, SequenceSet};
use crate::common::plane::{Plane, CHROMA_PADDING, LUMA_PADDING};
use crate::error::{DecodeError, Result};

/// Motion vector in quarters of a luma sample: horizontal, then vertical.
pub type Vector = [i16; 2];

/// Motion of a macroblock. Intra macroblocks have no reference at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Motion {
    /// The vector of each 4x4 block in raster order. It is zero without a reference.
    pub vectors: [Vector; 16],
    /// The index in the list for each 8x8 block, or -1.
    pub references: [i8; 4],
    /// The same with the slot of the reference picture, which does not depend on the slice.
    pub slots: [i8; 4],
}

impl Motion {
    pub const NONE: Self = Self {
        vectors: [[0; 2]; 16],
        references: [-1; 4],
        slots: [-1; 4],
    };
}

/// A decoded picture.
#[derive(Debug)]
pub struct Picture {
    pub planes: Planes,
    pub format: SampleFormat,
    /// Motion of each macroblock, for the direct predictions of other pictures and for the deblocking filter.
    /// The second list is empty without B slices.
    pub motion: [Vec<Motion>; 2],
    /// Distinguishes the pictures that can be references at the same time.
    pub id: u32,
    /// Ids of the reference pictures in the slots that `motion` refers to.
    pub slot_ids: Vec<u32>,
    /// Picture order count.
    pub order: i32,
    /// Position of the first visible sample.
    pub visible_from: [u32; 2],
    pub visible_size: [u32; 2],
    pub color: ColorInfo,
}

impl Picture {
    /// The motion of a macroblock, for each list.
    #[inline]
    pub fn motion_of(&self, address: usize) -> [Option<&Motion>; 2] {
        [self.motion[0].get(address), self.motion[1].get(address)]
    }

    /// Makes room for the second list, before a B slice.
    pub fn add_second_list(&mut self) -> Result<()> {
        if self.motion[1].is_empty() {
            let len = self.motion[0].len();
            add_no_motion(&mut self.motion[1], len)?;
        }
        Ok(())
    }

    fn new(mb_width: usize, mb_height: usize, format: SampleFormat) -> Result<Self> {
        let mut motion = Vec::new();
        add_no_motion(&mut motion, mb_width * mb_height)?;
        Ok(Self {
            planes: new_planes(mb_width, mb_height, format)?,
            format,
            motion: [motion, Vec::new()],
            id: 0,
            slot_ids: Vec::new(),
            order: 0,
            visible_from: [0; 2],
            visible_size: [0; 2],
            color: ColorInfo::default(),
        })
    }
}

fn new_planes(mb_width: usize, mb_height: usize, format: SampleFormat) -> Result<Planes> {
    /// Planes that are black or, for the chroma of gray pictures, without any color.
    fn planes<P: Sample>(mb_size: [usize; 2], format: SampleFormat) -> Result<[Plane<P>; 3]> {
        let plane = |block: [usize; 2], padding| {
            Plane::new(mb_size[0] * block[0], mb_size[1] * block[1], padding).ok_or(DecodeError::OutOfMemory)
        };
        let chroma_block = format.chroma.block_size();
        // The blocks must fit in the border.
        let chroma_padding = match format.chroma {
            ChromaFormat::Gray | ChromaFormat::Yuv420 => CHROMA_PADDING,
            ChromaFormat::Yuv422 | ChromaFormat::Yuv444 => LUMA_PADDING,
        };
        let chroma = || {
            let mut plane = plane(chroma_block, chroma_padding)?;
            if format.chroma == ChromaFormat::Gray {
                let depth = format.depth(1);
                plane.samples_mut().fill(P::clip(1 << (depth - 1), depth));
            }
            Ok(plane)
        };
        Ok([plane([16, 16], LUMA_PADDING)?, chroma()?, chroma()?])
    }
    let mb_size = [mb_width, mb_height];
    #[cfg(feature = "deep-color")]
    if format.is_deep() {
        return Ok(Planes::Words(planes(mb_size, format)?));
    }
    Ok(Planes::Bytes(planes(mb_size, format)?))
}

/// Fills a list without vectors.
fn add_no_motion(list: &mut Vec<Motion>, len: usize) -> Result<()> {
    list.try_reserve_exact(len).map_err(|_| DecodeError::OutOfMemory)?;
    list.resize(len, Motion::NONE);
    Ok(())
}

/// Pictures that are used again once nothing refers to them.
#[derive(Debug, Default)]
pub struct Pool {
    pictures: Vec<Arc<Picture>>,
    next_id: u32,
}

impl Pool {
    /// A picture with any content.
    pub fn take(&mut self, sequence: &SequenceSet) -> Result<Picture> {
        let size = [sequence.mb_width as usize, sequence.mb_height as usize];
        let has_size = |picture: &Arc<Picture>| {
            let luma_size = with_planes!(&picture.planes, planes => [planes[0].width(), planes[0].height()]);
            luma_size == size.map(|macroblocks| macroblocks * 16) && picture.format == sequence.format
        };
        self.pictures.retain(has_size);
        let mut picture = None;
        if let Some(free) = self.pictures.iter().position(|picture| Arc::strong_count(picture) == 1) {
            picture = Arc::into_inner(self.pictures.swap_remove(free));
        }
        let mut picture = match picture {
            Some(picture) => picture,
            None => Picture::new(size[0], size[1], sequence.format)?,
        };
        picture.motion[1].clear();
        picture.id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        picture.visible_from = [sequence.crop.left, sequence.crop.top];
        picture.visible_size = sequence.visible_size();
        picture.color = sequence.color;
        Ok(picture)
    }

    /// Shares a picture, and takes it back when nothing else has it any more.
    pub fn share(&mut self, picture: Picture) -> Arc<Picture> {
        let picture = Arc::new(picture);
        self.pictures.push(Arc::clone(&picture));
        picture
    }
}
