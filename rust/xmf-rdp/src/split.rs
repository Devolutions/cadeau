//! Makes the views of the server: MS-RDPEGFX, 3.3.8.3.

use xmf_color::bgra_row_to_yuv444;
use xmf_h264::{EncodeError, Image, ImagePlane};

use crate::blocks::BLOCK;
use crate::server::Source;
use crate::views::Layout;

const BYTES_PER_PIXEL: usize = 4;
const PIXELS: usize = BLOCK * BLOCK;
const HALF: usize = BLOCK / 2;

/// Largest difference between a sample and the average of its block that nobody sees.
const SAME: u8 = 1;

/// A 4:2:0 picture.
#[derive(Debug, Clone)]
pub(crate) struct Picture {
    width: usize,
    height: usize,
    /// Y, U and V, without bytes between the rows.
    planes: [Vec<u8>; 3],
}

impl Picture {
    /// Both sizes must be multiples of 16.
    pub(crate) fn new(width: usize, height: usize) -> Self {
        let plane = |len| vec![0; len];
        Self {
            width,
            height,
            planes: [
                plane(width * height),
                plane(width * height / 4),
                plane(width * height / 4),
            ],
        }
    }

    pub(crate) fn image(&self) -> Result<Image<'_>, EncodeError> {
        let [y, u, v] = &self.planes;
        let plane = |data, stride| ImagePlane { data, stride };
        let size = |len| u32::try_from(len).unwrap_or(u32::MAX);
        let (chroma_stride, planes) = (self.width / 2, (y, u, v));
        Image::new(
            size(self.width),
            size(self.height),
            [
                plane(planes.0, self.width),
                plane(planes.1, chroma_stride),
                plane(planes.2, chroma_stride),
            ],
        )
    }

    /// Writes some samples in a row of a plane, and returns whether they are new.
    fn write(&mut self, plane: usize, x: usize, y: usize, samples: &[u8]) -> bool {
        let stride = if plane == 0 { self.width } else { self.width / 2 };
        let target = &mut self.planes[plane][y * stride + x..][..samples.len()];
        let is_new = target != samples;
        target.copy_from_slice(samples);
        is_new
    }
}

/// What a block changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Written {
    /// Whether the main view has new samples.
    pub(crate) main: bool,
    /// Whether the auxiliary view has new samples.
    pub(crate) auxiliary: bool,
    /// Whether the main view alone would show other colors.
    pub(crate) needs_auxiliary: bool,
}

/// The samples of a block of 16x16 pixels, one per pixel.
struct Samples {
    /// Y, U and V.
    channels: [[u8; PIXELS]; 3],
}

impl Samples {
    /// Reads a block of the source. After its last column and row, they are repeated.
    fn read(source: &Source<'_>, x: usize, y: usize) -> Self {
        let mut channels = [[0; PIXELS]; 3];
        let [luma, u, v] = &mut channels;
        let rows = luma.chunks_exact_mut(BLOCK).zip(u.chunks_exact_mut(BLOCK));
        for (i, ((luma, u), v)) in rows.zip(v.chunks_exact_mut(BLOCK)).enumerate() {
            let row = &source.data[(y + i).min(source.height - 1) * source.stride..];
            let row = &row[x * BYTES_PER_PIXEL..source.width.min(x + BLOCK) * BYTES_PER_PIXEL];
            let mut repeated = [0; BLOCK * BYTES_PER_PIXEL];
            let row = if row.len() == repeated.len() {
                row
            } else {
                let last = &row[row.len() - BYTES_PER_PIXEL..];
                repeated
                    .chunks_exact_mut(BYTES_PER_PIXEL)
                    .for_each(|pixel| pixel.copy_from_slice(last));
                repeated[..row.len()].copy_from_slice(row);
                &repeated
            };
            bgra_row_to_yuv444(row, luma, u, v).expect("all the rows have 16 pixels");
        }
        Self { channels }
    }

    fn at(&self, channel: usize, x: usize, y: usize) -> u8 {
        self.channels[channel][y * BLOCK + x]
    }

    /// Averages of 2x2 pixels.
    fn averages(&self, channel: usize) -> [u8; PIXELS / 4] {
        core::array::from_fn(|i| {
            let (x, y) = (i % HALF * 2, i / HALF * 2);
            let block = [(0, 0), (1, 0), (0, 1), (1, 1)];
            let sum: u16 = block
                .iter()
                .map(|(a, b)| u16::from(self.at(channel, x + a, y + b)))
                .sum();
            u8::try_from((sum + 2) / 4).expect("it is an average")
        })
    }

    /// Whether 2x2 pixels have other colors than their average.
    fn has_details(&self, channel: usize, averages: &[u8; PIXELS / 4]) -> bool {
        let samples = self.channels[channel].iter().enumerate();
        samples.fold(false, |found, (i, sample)| {
            let average = averages[i / BLOCK / 2 * HALF + i % BLOCK / 2];
            found | (sample.abs_diff(average) > SAME)
        })
    }
}

/// Converts the block at this position, in pixels, and writes it in the views.
pub(crate) fn write_block(
    source: &Source<'_>,
    main: &mut Picture,
    auxiliary: Option<(&mut Picture, Layout)>,
    x: usize,
    y: usize,
) -> Written {
    let samples = Samples::read(source, x, y);
    let mut written = Written {
        main: false,
        auxiliary: false,
        needs_auxiliary: false,
    };
    for (i, row) in samples.channels[0].chunks_exact(BLOCK).enumerate() {
        written.main |= main.write(0, x, y + i, row);
    }
    for channel in 1..3 {
        let averages = samples.averages(channel);
        for (i, row) in averages.chunks_exact(HALF).enumerate() {
            written.main |= main.write(channel, x / 2, y / 2 + i, row);
        }
        written.needs_auxiliary |= auxiliary.is_some() && samples.has_details(channel, &averages);
    }
    match auxiliary {
        None => {}
        Some((auxiliary, Layout::V1)) => {
            for channel in 1..3 {
                for i in 0..HALF {
                    let row = &samples.channels[channel][(2 * i + 1) * BLOCK..][..BLOCK];
                    written.auxiliary |= auxiliary.write(0, x, y + (channel - 1) * HALF + i, row);
                    let row: [u8; HALF] = core::array::from_fn(|column| samples.at(channel, 2 * column + 1, 2 * i));
                    written.auxiliary |= auxiliary.write(channel, x / 2, y / 2 + i, &row);
                }
            }
        }
        Some((auxiliary, Layout::V2)) => {
            let width = auxiliary.width;
            for channel in 1..3 {
                let part = channel - 1;
                for i in 0..BLOCK {
                    let row: [u8; HALF] = core::array::from_fn(|column| samples.at(channel, 2 * column + 1, i));
                    written.auxiliary |= auxiliary.write(0, part * width / 2 + x / 2, y + i, &row);
                }
                for i in 0..HALF {
                    for plane in 1..3 {
                        let first = 2 * (plane - 1);
                        let row: [u8; HALF / 2] =
                            core::array::from_fn(|column| samples.at(channel, 4 * column + first, 2 * i + 1));
                        written.auxiliary |= auxiliary.write(plane, part * width / 4 + x / 4, y / 2 + i, &row);
                    }
                }
            }
        }
    }
    written
}
