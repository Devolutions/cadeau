//! Pictures that something else decodes, such as WebCodecs in a browser.

use xmf_color::Plane;

/// A decoded 4:2:0 picture with 8 bits per sample, for a [`Joiner`](crate::Joiner).
#[derive(Debug, Clone, Copy)]
pub struct Picture<'a> {
    /// The samples.
    pub planes: Planes<'a>,
    /// Width, in pixels.
    pub width: usize,
    /// Height, in pixels.
    pub height: usize,
}

/// The samples of a [`Picture`]. There is a sample of U and V for 2x2 pixels, also when a size is odd.
#[derive(Debug, Clone, Copy)]
pub enum Planes<'a> {
    /// Y, U and V.
    I420([Plane<'a>; 3]),
    /// Y, then a plane with U and V in turn. Decoders in hardware often have this.
    Nv12([Plane<'a>; 2]),
}

impl Picture<'_> {
    /// Whether the planes have all the samples.
    pub(crate) fn is_complete(&self) -> bool {
        let has_rows = |plane: &Plane<'_>, width: usize, height: usize| {
            let len = height.saturating_sub(1).checked_mul(plane.stride);
            let len = len.and_then(|len| len.checked_add(width));
            width <= plane.stride && len.is_some_and(|len| len <= plane.data.len())
        };
        let (width, height) = (self.width.div_ceil(2), self.height.div_ceil(2));
        match &self.planes {
            Planes::I420([y, u, v]) => {
                has_rows(y, self.width, self.height) && has_rows(u, width, height) && has_rows(v, width, height)
            }
            Planes::Nv12([y, uv]) => has_rows(y, self.width, self.height) && has_rows(uv, 2 * width, height),
        }
    }

    pub(crate) fn luma(&self) -> Plane<'_> {
        match self.planes {
            Planes::I420([y, ..]) | Planes::Nv12([y, _]) => y,
        }
    }

    /// The samples of U (0) or V (1) from this column and row of the plane.
    pub(crate) fn chroma_row(&self, channel: usize, x: usize, y: usize) -> ChromaRow<'_> {
        match &self.planes {
            Planes::I420(planes) => {
                let plane = &planes[1 + channel];
                ChromaRow {
                    data: &plane.data[y * plane.stride + x..],
                    step: 1,
                }
            }
            Planes::Nv12([_, uv]) => ChromaRow {
                data: &uv.data[y * uv.stride + 2 * x + channel..],
                step: 2,
            },
        }
    }
}

/// A row of U or V.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ChromaRow<'a> {
    data: &'a [u8],
    /// 2 if the samples of U and V are in turn.
    step: usize,
}

impl ChromaRow<'_> {
    #[inline]
    pub(crate) fn at(&self, x: usize) -> u8 {
        self.data[x * self.step]
    }
}

/// How the samples of a picture are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PictureFormat {
    /// The planes of Y, U and V.
    #[default]
    I420,
    /// The plane of Y, then one with U and V in turn.
    Nv12,
}

/// Memory for a picture of another decoder, which writes in it without another copy.
#[derive(Debug, Clone, Default)]
pub(crate) struct PictureBuffer {
    format: PictureFormat,
    width: usize,
    height: usize,
    samples: Vec<u8>,
}

impl PictureBuffer {
    /// Makes room for a picture, and returns the bytes to write: the planes, without bytes between them or between their rows.
    /// They still have old samples.
    ///
    /// Returns `None` if the picture is empty or has more than `max_pixels`. The buffer then stays as it is.
    pub(crate) fn start(
        &mut self,
        format: PictureFormat,
        width: usize,
        height: usize,
        max_pixels: usize,
    ) -> Option<&mut [u8]> {
        let pixels = width.checked_mul(height)?;
        if pixels == 0 || pixels > max_pixels {
            return None;
        }
        let chroma = width.div_ceil(2) * height.div_ceil(2);
        self.samples.resize(pixels.checked_add(2 * chroma)?, 0);
        (self.format, self.width, self.height) = (format, width, height);
        Some(&mut self.samples)
    }

    /// The picture. It is empty if there was none.
    pub(crate) fn picture(&self) -> Picture<'_> {
        let (y, chroma) = self.samples.split_at(self.width * self.height);
        let y = Plane {
            data: y,
            stride: self.width,
        };
        let stride = self.width.div_ceil(2);
        let planes = match self.format {
            PictureFormat::I420 => {
                let (u, v) = chroma.split_at(chroma.len() / 2);
                Planes::I420([y, Plane { data: u, stride }, Plane { data: v, stride }])
            }
            PictureFormat::Nv12 => Planes::Nv12([
                y,
                Plane {
                    data: chroma,
                    stride: 2 * stride,
                },
            ]),
        };
        Picture {
            planes,
            width: self.width,
            height: self.height,
        }
    }
}
