//! Pictures that the recorder encodes.

use xmf_color::{bgra_to_yuv420, bgra_to_yuv444, Plane, PlaneMut, Size, Yuv420Mut, Yuv444Mut};

/// How many samples the colors of a picture have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Chroma {
    /// One for 2x2 pixels.
    #[default]
    I420,
    /// One for each pixel.
    I444,
}

impl Chroma {
    /// Returns the format for a value of `XmfRecorderChroma`.
    pub(crate) fn from_c(format: u32) -> Option<Self> {
        match format {
            0 => Some(Self::I420),
            1 => Some(Self::I444),
            _ => None,
        }
    }
}

/// Frame to encode, in YCbCr. There are no bytes between the rows.
pub(crate) struct Picture {
    width: u32,
    height: u32,
    size: Size,
    chroma: Chroma,
    chroma_width: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl Picture {
    /// Creates a 4:2:0 picture. Returns `None` if there is not enough memory.
    pub(crate) fn new(size: Size) -> Option<Self> {
        Self::with_chroma(size, Chroma::I420)
    }

    pub(crate) fn with_chroma(size: Size, chroma: Chroma) -> Option<Self> {
        let (width, height) = (u32::try_from(size.width).ok()?, u32::try_from(size.height).ok()?);
        let (chroma_width, chroma_height) = match chroma {
            Chroma::I420 => (size.width.div_ceil(2), size.height.div_ceil(2)),
            Chroma::I444 => (size.width, size.height),
        };
        Some(Self {
            width,
            height,
            size,
            chroma,
            chroma_width,
            y: zeros(size.width, size.height)?,
            u: zeros(chroma_width, chroma_height)?,
            v: zeros(chroma_width, chroma_height)?,
        })
    }

    /// Creates a picture whose size is even, for a frame of this size.
    pub(crate) fn even(size: Size, chroma: Chroma) -> Option<Self> {
        let size = Size {
            width: size.width.checked_next_multiple_of(2)?,
            height: size.height.checked_next_multiple_of(2)?,
        };
        Self::with_chroma(size, chroma)
    }

    /// Whether [`Self::even`] would give a picture of the same size.
    pub(crate) fn is_even_size_of(&self, size: Size) -> bool {
        size.width.checked_next_multiple_of(2) == Some(self.size.width)
            && size.height.checked_next_multiple_of(2) == Some(self.size.height)
    }

    /// Replaces the whole picture, which has the size of [`Self::even`]. Returns `false` if the frame is invalid.
    ///
    /// A column and a row that the frame does not have are a copy of its last one. The chroma planes of 4:2:0 always have them.
    pub(crate) fn update_all(&mut self, frame: Plane<'_>, size: Size) -> bool {
        if !self.update(frame, size) {
            return false;
        }
        let stride = self.size.width;
        if size.width == 0 || size.height == 0 {
            return true;
        }
        let planes = match self.chroma {
            Chroma::I420 => 1,
            Chroma::I444 => 3,
        };
        for plane in [&mut self.y, &mut self.u, &mut self.v].into_iter().take(planes) {
            if size.width < stride {
                for row in plane.chunks_exact_mut(stride) {
                    row[size.width] = row[size.width - 1];
                }
            }
            if size.height < self.size.height {
                let last = (size.height - 1) * stride;
                plane.copy_within(last..last + stride, last + stride);
            }
        }
        true
    }

    /// Replaces the top left corner of the picture. Returns `false` if the frame is too large or invalid.
    pub(crate) fn update(&mut self, frame: Plane<'_>, size: Size) -> bool {
        if size.width > self.size.width || size.height > self.size.height {
            return false;
        }
        let plane = |data, stride| PlaneMut { data, stride };
        let y = plane(&mut self.y, self.size.width);
        let u = plane(&mut self.u, self.chroma_width);
        let v = plane(&mut self.v, self.chroma_width);
        match self.chroma {
            Chroma::I420 => bgra_to_yuv420(frame, &mut Yuv420Mut { y, u, v }, size).is_ok(),
            Chroma::I444 => bgra_to_yuv444(frame, &mut Yuv444Mut { y, u, v }, size).is_ok(),
        }
    }

    pub(crate) fn chroma(&self) -> Chroma {
        self.chroma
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
