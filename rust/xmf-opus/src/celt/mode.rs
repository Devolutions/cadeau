//! The only mode of CELT in Opus: 48 kHz, with frames of 2.5 to 20 ms.

use std::f64::consts::PI;
use std::sync::OnceLock;

use super::fft::Fft;
pub(super) use super::tables::BANDS;
use crate::math::{cos, sin};

pub(crate) const BAND_COUNT: usize = 21;
/// Coefficients of a frame of 2.5 ms, which is the length of a short block.
pub(crate) const SHORT_LEN: usize = 120;
/// Samples that a block shares with the next one.
pub(crate) const OVERLAP: usize = 120;
/// log2 of the number of short blocks in the longest frame.
pub(crate) const MAX_LOG_BLOCKS: usize = 3;
/// Coefficients of the longest frame.
pub(crate) const MAX_FRAME_LEN: usize = SHORT_LEN << MAX_LOG_BLOCKS;
/// Coefficients of the widest band in the longest frame.
pub(super) const MAX_BAND_LEN: usize = (100 - 78) << MAX_LOG_BLOCKS;
/// The part of the previous sample that is taken away before encoding.
pub(crate) const PREEMPHASIS: f32 = 0.850_006_1;

/// One value for each band, for two channels.
pub(crate) type BandValues = [[f32; BAND_COUNT]; 2];

/// First coefficient of a band.
#[inline(always)]
pub(super) fn band_start(band: usize, log_blocks: usize) -> usize {
    usize::from(BANDS[band]) << log_blocks
}

/// Number of coefficients of a band.
#[inline(always)]
pub(super) fn band_len(band: usize, log_blocks: usize) -> usize {
    usize::from(BANDS[band + 1] - BANDS[band]) << log_blocks
}

/// Tables of the transforms.
#[derive(Debug)]
pub(crate) struct Mode {
    pub(crate) window: [f32; OVERLAP],
    /// The transforms of 960, 480, 240 and 120 coefficients.
    pub(crate) transforms: [Transform; MAX_LOG_BLOCKS + 1],
}

#[derive(Debug)]
pub(crate) struct Transform {
    pub(crate) fft: Fft,
    /// `cos(2 pi (i + 1/8) / n)`, for half of a block with its overlap, `n`.
    pub(super) rotation: Vec<f32>,
}

/// The tables of libopus are written with 8 digits. This does the same, to get the same bits.
fn with_8_digits(x: f64) -> f32 {
    let mut scale = 1.0;
    while x != 0.0 && x.abs() * scale < 1e7 {
        scale *= 10.0;
    }
    ((x * scale).round() / scale) as f32
}

fn twiddles() -> Vec<[f32; 2]> {
    (0..480)
        .map(|i| match i {
            120 => [6.123_234e-17, -1.0],
            240 => [-1.0, -1.224_646_8e-16],
            360 => [-1.836_970_2e-16, 1.0],
            _ => {
                let phase = -2.0 * PI / 480.0 * f64::from(i);
                [with_8_digits(cos(phase)), with_8_digits(sin(phase))]
            }
        })
        .collect()
}

impl Mode {
    fn new() -> Self {
        let twiddles = twiddles();
        let mut window = [0.0; OVERLAP];
        for (i, value) in window.iter_mut().enumerate() {
            let s = sin(0.5 * PI * (i as f64 + 0.5) / OVERLAP as f64);
            *value = with_8_digits(sin(0.5 * PI * s * s));
        }
        let transforms = [0, 1, 2, 3].map(|shift| {
            let n = 1920 >> shift;
            Transform {
                fft: Fft::new(480 >> shift, &twiddles),
                rotation: (0..n / 2)
                    .map(|i| with_8_digits(cos(2.0 * PI * (f64::from(i) + 0.125) / f64::from(n))))
                    .collect(),
            }
        });
        Self { window, transforms }
    }

    pub(crate) fn get() -> &'static Self {
        static MODE: OnceLock<Mode> = OnceLock::new();
        MODE.get_or_init(Self::new)
    }
}
