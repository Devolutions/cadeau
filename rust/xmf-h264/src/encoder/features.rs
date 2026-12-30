//! Index of the blocks of a picture by the sum of their samples.
//!
//! A block that moved far away has the same sum, which is a fast way to find it on a screen.

use super::picture::Picture;

/// Side of the blocks.
const SIDE: usize = 8;
const SUM_COUNT: usize = SIDE * SIDE * 255 + 1;
/// Cost of a block in proportion of the quantizer step, and what is added to the step.
const COST_BY_STEP: u32 = 30;
const ADDED_STEP: u32 = 160;

/// Quantizer steps, in sixteenths.
static STEPS: [u16; 52] = [
    10, 11, 13, 14, 16, 18, 20, 22, 26, 28, 32, 36, 40, 44, 52, 56, 64, 72, 80, 88, 104, 112, 128, 144, 160, 176, 208,
    224, 256, 288, 320, 352, 416, 448, 512, 576, 640, 704, 832, 896, 1024, 1152, 1280, 1408, 1664, 1792, 2048, 2304,
    2560, 2816, 3328, 3584,
];

/// The positions of the blocks of 8x8 of a picture, by sum of samples.
#[derive(Debug, Clone)]
pub(super) struct Features {
    /// Where the positions with each sum start, and one more to end the last ones.
    starts: Vec<u32>,
    positions: Vec<[u16; 2]>,
    /// Whether these are the positions of the picture.
    pub(super) is_ready: bool,
    /// Costs above which a longer search is worth it. They stay when the picture changes.
    pub(super) threshold_16x16: u32,
    pub(super) threshold_8x8: u32,
}

impl Features {
    /// Prepares the index for pictures of this size. Returns `None` if there is not enough memory.
    pub(super) fn new(width: usize, height: usize) -> Option<Self> {
        let mut positions = Vec::new();
        positions
            .try_reserve_exact((width - SIDE).checked_mul(height - SIDE)?)
            .ok()?;
        Some(Features {
            starts: vec![0; SUM_COUNT + 1],
            positions,
            is_ready: false,
            threshold_16x16: u32::MAX,
            threshold_8x8: u32::MAX,
        })
    }

    /// Indexes a picture that was encoded with this average quantizer.
    pub(super) fn index(&mut self, picture: &Picture, average_quantizer: i32) {
        let plane = &picture.planes[0];
        let (width, height) = (plane.width() - SIDE, plane.height() - SIDE);
        let row = |y: usize| &plane.samples()[plane.position(0, y)..][..plane.width()];

        self.positions.resize(width * height, [0; 2]);
        self.starts.fill(0);
        // Counts the sums, then writes the positions where those with a smaller sum end.
        for_each_sum(width, height, row, |sum, _| self.starts[sum + 1] += 1);
        let mut total = 0;
        for start in &mut self.starts {
            total += *start;
            *start = total;
        }
        for_each_sum(width, height, row, |sum, position| {
            let start = &mut self.starts[sum];
            self.positions[*start as usize] = position;
            *start += 1;
        });
        // Each start is now the next one.
        self.starts.copy_within(..SUM_COUNT, 1);
        self.starts[0] = 0;

        let step = u32::from(STEPS[average_quantizer.clamp(0, 51) as usize]);
        self.threshold_16x16 = (COST_BY_STEP * (step + ADDED_STEP)) >> 3;
        self.threshold_8x8 = self.threshold_16x16 >> 2;
        self.is_ready = true;
    }

    /// The positions of the blocks with this sum of samples, in raster order.
    pub(super) fn positions(&self, sum: usize) -> &[[u16; 2]] {
        &self.positions[self.starts[sum] as usize..self.starts[sum + 1] as usize]
    }
}

/// Calls a function with the sums of the blocks, and their positions.
fn for_each_sum<'a>(
    width: usize,
    height: usize,
    row: impl Fn(usize) -> &'a [u8],
    mut each: impl FnMut(usize, [u16; 2]),
) {
    // Sums of the columns of 8 samples.
    let mut columns = vec![0u16; width + SIDE];
    for y in 0..SIDE - 1 {
        for (column, &sample) in columns.iter_mut().zip(row(y)) {
            *column += u16::from(sample);
        }
    }
    for y in 0..height {
        for (column, &sample) in columns.iter_mut().zip(row(y + SIDE - 1)) {
            *column += u16::from(sample);
        }
        let mut sum: u16 = columns[..SIDE - 1].iter().sum();
        for x in 0..width {
            sum += columns[x + SIDE - 1];
            each(sum.into(), [x as u16, y as u16]);
            sum -= columns[x];
        }
        for (column, &sample) in columns.iter_mut().zip(row(y)) {
            *column -= u16::from(sample);
        }
    }
}
