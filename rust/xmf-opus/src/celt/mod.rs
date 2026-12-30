//! The codec for music, and for the high frequencies of voices. It codes the spectrum of each frame.

mod bands;
mod coder;
mod comb;
mod decisions;
pub(crate) mod decoder;
pub(crate) mod encoder;
mod energy;
mod fft;
mod lpc;
mod mdct;
mod mode;
mod pitch;
mod pulses;
mod rate;
#[rustfmt::skip]
mod tables;
mod vectors;
mod vq;

pub(crate) use encoder::SilkInfo;
pub(crate) use fft::Complexes;
pub(crate) use mode::Mode;
pub(crate) use vectors::{inner_product, loudest};

/// The change of the time resolution of a band: positive for a better resolution in frequency.
fn time_change(log_blocks: usize, transient: bool, select: bool, flag: bool) -> i32 {
    const CHANGES: [[i8; 8]; 4] = [
        [0, -1, 0, -1, 0, -1, 0, -1],
        [0, -1, 0, -2, 1, 0, 1, -1],
        [0, -2, 0, -3, 2, 0, 1, -1],
        [0, -2, 0, -3, 3, 0, 1, -1],
    ];
    i32::from(CHANGES[log_blocks][4 * usize::from(transient) + 2 * usize::from(select) + usize::from(flag)])
}
