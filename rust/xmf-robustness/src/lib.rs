//! Tests the readers and the decoders of XMF with random input.
//!
//! A [`Target`] is a function that accepts any bytes, and panics when a result is wrong. [`Target::input`] makes an input from a
//! seed and a number, and always the same one. See `README.md` for how to run them.

#![forbid(unsafe_code)]

mod input;
mod random;
mod seeds;
mod targets;

use std::sync::OnceLock;

pub use random::{damage, Random};
pub use targets::TARGETS;

/// A valid input, from which damaged ones are made.
#[derive(Debug, Clone, Default)]
pub struct Seed {
    /// The bytes.
    pub data: Vec<u8>,
    /// Positions that are more important than the others, such as the starts of the packets.
    pub starts: Vec<usize>,
}

/// A part of the library to test.
#[derive(Debug)]
pub struct Target {
    /// Its name, for the command line.
    pub name: &'static str,
    /// Tests one input.
    pub run: fn(&[u8]),
    make_seeds: fn() -> Vec<Seed>,
    seeds: OnceLock<Vec<Seed>>,
}

impl Target {
    const fn new(name: &'static str, make_seeds: fn() -> Vec<Seed>, run: fn(&[u8])) -> Self {
        Self {
            name,
            run,
            make_seeds,
            seeds: OnceLock::new(),
        }
    }

    /// Returns the target with this name.
    #[must_use]
    pub fn find(name: &str) -> Option<&'static Self> {
        TARGETS.iter().find(|target| target.name == name)
    }

    /// Returns the valid inputs.
    ///
    /// # Panics
    ///
    /// Panics when the test files of the crates cannot be read.
    pub fn seeds(&self) -> &[Seed] {
        self.seeds.get_or_init(self.make_seeds)
    }

    /// Makes the damaged input that has this number.
    ///
    /// # Panics
    ///
    /// Panics when the test files of the crates cannot be read.
    #[must_use]
    pub fn input(&self, seed: u64, number: u64) -> Vec<u8> {
        let name = self
            .name
            .bytes()
            .fold(0, |hash: u64, byte| hash.wrapping_mul(131).wrapping_add(byte.into()));
        let start = Random::new(seed ^ name.rotate_left(32)).number();
        let mut random = Random::new(start ^ number.wrapping_mul(0xD6E8_FEB8_6659_FD93));
        let seeds = self.seeds();
        let Seed { data, starts } = &seeds[random.below(seeds.len())];
        let other = &seeds[random.below(seeds.len())].data;
        let mut data = data.clone();
        damage(&mut random, &mut data, starts, other);
        data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A number would not be enough to make a damaged input again.
    #[test]
    fn valid_inputs_are_always_the_same() {
        for target in &TARGETS {
            let (first, second) = ((target.make_seeds)(), (target.make_seeds)());
            let is_same = |(first, second): (&Seed, &Seed)| first.data == second.data && first.starts == second.starts;
            assert!(
                first.len() == second.len() && first.iter().zip(&second).all(is_same),
                "{}",
                target.name
            );
        }
    }
}
