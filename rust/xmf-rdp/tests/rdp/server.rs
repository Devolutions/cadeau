//! A simple server, written only from the specification.

use xmf_color::{bgra_to_yuv444, Plane, PlaneMut, Size, Yuv444Mut};
use xmf_h264::{Encoder, EncoderConfig, FrameFlags, Image, ImagePlane, RateControl};
use xmf_rdp::{Codec, MainChroma, Rect, Region};

pub(crate) const BYTES_PER_PIXEL: usize = 4;

pub(crate) fn region(x: usize, y: usize, width: usize, height: usize) -> Region {
    Region {
        rect: Rect { x, y, width, height },
        quantizer: 20,
        is_progressive: false,
        quality: 80,
    }
}

/// An image with a size that is a multiple of 16.
#[derive(Clone)]
pub(crate) struct Picture {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) bgra: Vec<u8>,
}

impl Picture {
    pub(crate) fn new(width: usize, height: usize, color: impl Fn(usize, usize) -> [u8; 3]) -> Self {
        let pixels = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
        let bgra = pixels
            .flat_map(|(x, y)| {
                let [r, g, b] = color(x, y);
                [b, g, r, 255]
            })
            .collect();
        Self { width, height, bgra }
    }

    /// Smooth colors, with lines of one pixel in strong colors as in colored text.
    pub(crate) fn text(width: usize, height: usize, seed: usize) -> Self {
        Self::new(width, height, |x, y| {
            let (cell_x, cell_y) = ((x + seed) / 8, y / 12);
            match ((x + seed) % 8, y % 12, (cell_x * 7 + cell_y * 3) % 3) {
                (1, 2..=9, 0) | (2..=5, 5, 0) => [220, 20, 30],
                (2, 2..=9, 1) | (1..=5, 8, 1) => [20, 30, 230],
                (4, 2..=9, 2) | (1..=6, 2, 2) => [10, 140, 40],
                _ => [250, 250, 245],
            }
        })
    }

    pub(crate) fn pixel(&self, x: usize, y: usize) -> &[u8] {
        &self.bgra[(y * self.width + x) * BYTES_PER_PIXEL..][..BYTES_PER_PIXEL]
    }
}

/// Y, U and V in 4:2:0.
pub(crate) struct Planes {
    width: usize,
    height: usize,
    planes: [Vec<u8>; 3],
}

impl Planes {
    fn new(width: usize, height: usize, sample: impl Fn(usize, usize, usize) -> u8) -> Self {
        let plane = |i: usize| {
            let divisor = if i == 0 { 1 } else { 2 };
            let rows = (0..height / divisor).flat_map(|y| (0..width / divisor).map(move |x| (x, y)));
            rows.map(|(x, y)| sample(i, x, y)).collect()
        };
        Self {
            width,
            height,
            planes: [plane(0), plane(1), plane(2)],
        }
    }
}

/// Makes the main and the auxiliary view.
pub(crate) fn split(picture: &Picture, codec: Codec) -> [Planes; 2] {
    split_with(picture, codec, MainChroma::Average)
}

/// Makes the views, with these U and V in the main one.
pub(crate) fn split_with(picture: &Picture, codec: Codec, main_chroma: MainChroma) -> [Planes; 2] {
    let (width, height) = (picture.width, picture.height);
    let mut samples = [(); 3].map(|()| vec![0; width * height]);
    let [y, u, v] = &mut samples;
    let plane = |data| PlaneMut { data, stride: width };
    let source = Plane {
        data: &picture.bgra,
        stride: width * BYTES_PER_PIXEL,
    };
    let mut planes = Yuv444Mut {
        y: plane(y),
        u: plane(u),
        v: plane(v),
    };
    bgra_to_yuv444(source, &mut planes, Size { width, height }).unwrap();

    // `i` is 0 for Y, 1 for U and 2 for V.
    let at = |i: usize, x: usize, y: usize| samples[i][y * width + x];
    let main = Planes::new(width, height, |i, x, y| {
        if i == 0 {
            return at(0, x, y);
        }
        if main_chroma == MainChroma::First {
            return at(i, 2 * x, 2 * y);
        }
        let block = [(0, 0), (1, 0), (0, 1), (1, 1)];
        let sum: u32 = block.iter().map(|(a, b)| u32::from(at(i, 2 * x + a, 2 * y + b))).sum();
        u8::try_from((sum + 2) / 4).unwrap()
    });
    let auxiliary = Planes::new(width, height, |i, x, y| match (codec, i) {
        (Codec::Avc420, _) => unreachable!("it has no auxiliary view"),
        (Codec::Avc444, 0) => {
            let row = y / 16 * 16 + y % 8 * 2 + 1;
            at(if y % 16 < 8 { 1 } else { 2 }, x, row)
        }
        (Codec::Avc444, _) => at(i, 2 * x + 1, 2 * y),
        (Codec::Avc444V2, 0) => {
            let half = width / 2;
            at(1 + x / half, x % half * 2 + 1, y)
        }
        (Codec::Avc444V2, _) => {
            let quarter = width / 4;
            at(1 + x / quarter, x % quarter * 4 + 2 * (i - 1), 2 * y + 1)
        }
    });
    [main, auxiliary]
}

/// Encodes the views with one encoder, as the specification requires.
pub(crate) struct ViewEncoder(Encoder);

impl ViewEncoder {
    pub(crate) fn new(width: usize, height: usize, quantizer: u8) -> Self {
        let mut config = EncoderConfig::new(u32::try_from(width).unwrap(), u32::try_from(height).unwrap());
        config.rate_control = RateControl::Constant;
        config.quantizer = quantizer;
        Self(Encoder::new(config).unwrap())
    }

    pub(crate) fn encode(&mut self, planes: &Planes) -> Vec<u8> {
        let plane = |i: usize| ImagePlane {
            data: &planes.planes[i],
            stride: planes.width / if i == 0 { 1 } else { 2 },
        };
        let (width, height) = (planes.width.try_into().unwrap(), planes.height.try_into().unwrap());
        let image = Image::new(width, height, [plane(0), plane(1), plane(2)]).unwrap();
        let packet = self.0.encode(&image, 0, FrameFlags::default()).unwrap().unwrap();
        packet.data.to_vec()
    }
}
