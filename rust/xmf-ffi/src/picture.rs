//! Pictures that the recorder encodes.

use xmf_color::{bgra_to_yuv420, Plane, PlaneMut, Size, Yuv420Mut};

/// Frame to encode, in YCbCr 4:2:0. There are no bytes between the rows.
pub(crate) struct Picture {
    width: u32,
    height: u32,
    size: Size,
    chroma_width: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl Picture {
    /// Returns `None` if there is not enough memory.
    pub(crate) fn new(width: u32, height: u32) -> Option<Self> {
        let size = Size {
            width: usize::try_from(width).ok()?,
            height: usize::try_from(height).ok()?,
        };
        let (chroma_width, chroma_height) = (size.width.div_ceil(2), size.height.div_ceil(2));
        Some(Self {
            width,
            height,
            size,
            chroma_width,
            y: zeros(size.width, size.height)?,
            u: zeros(chroma_width, chroma_height)?,
            v: zeros(chroma_width, chroma_height)?,
        })
    }

    /// Replaces the top left corner of the picture. Returns `false` if the frame is too large or invalid.
    pub(crate) fn update(&mut self, frame: Plane<'_>, size: Size) -> bool {
        if size.width > self.size.width || size.height > self.size.height {
            return false;
        }
        let plane = |data, stride| PlaneMut { data, stride };
        let mut target = Yuv420Mut {
            y: plane(&mut self.y, self.size.width),
            u: plane(&mut self.u, self.chroma_width),
            v: plane(&mut self.v, self.chroma_width),
        };
        bgra_to_yuv420(frame, &mut target, size).is_ok()
    }

    pub(crate) fn width(&self) -> u32 {
        self.width
    }

    pub(crate) fn height(&self) -> u32 {
        self.height
    }

    /// The Y, U and V planes, with the distance between their rows.
    pub(crate) fn planes(&self) -> [(&[u8], usize); 3] {
        [
            (&self.y, self.size.width),
            (&self.u, self.chroma_width),
            (&self.v, self.chroma_width),
        ]
    }
}

fn zeros(width: usize, height: usize) -> Option<Vec<u8>> {
    let len = width.checked_mul(height)?;
    let mut plane = Vec::new();
    plane.try_reserve_exact(len).ok()?;
    plane.resize(len, 0);
    Some(plane)
}
