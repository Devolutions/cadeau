use std::sync::Arc;

use super::sets::{ColorInfo, SequenceSet};
use crate::common::plane::{Plane, CHROMA_PADDING, LUMA_PADDING};
use crate::error::{DecodeError, Result};

/// Motion vector in quarters of a luma sample: horizontal, then vertical.
pub type Vector = [i16; 2];

/// Motion of a macroblock. Intra macroblocks have no reference at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Motion {
    /// For each list, the vector of each 4x4 block in raster order. It is zero without a reference.
    pub vectors: [[Vector; 16]; 2],
    /// For each list, the index in the list for each 8x8 block, or -1.
    pub references: [[i8; 4]; 2],
    /// The same with the slot of the reference picture, which does not depend on the slice.
    pub slots: [[i8; 4]; 2],
}

impl Motion {
    pub const NONE: Self = Self {
        vectors: [[[0; 2]; 16]; 2],
        references: [[-1; 4]; 2],
        slots: [[-1; 4]; 2],
    };
}

/// A decoded picture.
#[derive(Debug)]
pub struct Picture {
    /// Y, Cb and Cr.
    pub planes: [Plane; 3],
    /// Motion of each macroblock, for the direct predictions of other pictures and for the deblocking filter.
    pub motion: Vec<Motion>,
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
    fn new(mb_width: usize, mb_height: usize) -> Result<Self> {
        let plane = |mb_size, padding| {
            Plane::new(mb_width * mb_size, mb_height * mb_size, padding).ok_or(DecodeError::OutOfMemory)
        };
        let mut motion = Vec::new();
        motion
            .try_reserve_exact(mb_width * mb_height)
            .map_err(|_| DecodeError::OutOfMemory)?;
        motion.resize(mb_width * mb_height, Motion::NONE);
        Ok(Self {
            planes: [
                plane(16, LUMA_PADDING)?,
                plane(8, CHROMA_PADDING)?,
                plane(8, CHROMA_PADDING)?,
            ],
            motion,
            id: 0,
            slot_ids: Vec::new(),
            order: 0,
            visible_from: [0; 2],
            visible_size: [0; 2],
            color: ColorInfo::default(),
        })
    }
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
            let luma = &picture.planes[0];
            [luma.width(), luma.height()] == size.map(|macroblocks| macroblocks * 16)
        };
        self.pictures.retain(has_size);
        let mut picture = None;
        if let Some(free) = self.pictures.iter().position(|picture| Arc::strong_count(picture) == 1) {
            picture = Arc::into_inner(self.pictures.swap_remove(free));
        }
        let mut picture = match picture {
            Some(picture) => picture,
            None => Picture::new(size[0], size[1])?,
        };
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
