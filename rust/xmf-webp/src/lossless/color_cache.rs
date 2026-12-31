//! The last colors, found from a hash.

use crate::error::OutOfMemory;
use crate::memory;

#[derive(Debug, Clone)]
pub(super) struct ColorCache {
    colors: Vec<u32>,
    shift: u32,
}

impl ColorCache {
    /// Creates a cache of `1 << bits` transparent black colors.
    pub(super) fn new(bits: u32) -> Result<Self, OutOfMemory> {
        Ok(Self {
            colors: memory::zeros(1 << bits)?,
            shift: 32 - bits,
        })
    }

    #[inline]
    pub(super) fn index(&self, argb: u32) -> usize {
        (argb.wrapping_mul(0x1e35_a7bd) >> self.shift) as usize
    }

    #[inline]
    pub(super) fn insert(&mut self, argb: u32) {
        let index = self.index(argb);
        self.colors[index] = argb;
    }

    #[inline]
    pub(super) fn get(&self, index: usize) -> u32 {
        self.colors[index]
    }
}
