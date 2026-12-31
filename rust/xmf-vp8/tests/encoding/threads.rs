//! Compares encoders that have several threads with one that has a single thread.

use crate::conformance::encode;
use crate::sequence::Sequence;

/// Smaller pictures than these do not use several threads.
#[test]
fn packets_do_not_depend_on_the_number_of_threads() {
    // The debug build is slow.
    let (seed_step, pictures) = if cfg!(debug_assertions) { (4, 3) } else { (1, 5) };
    // Each speed, and most scenes with their settings. 75 has the largest coefficients.
    for seed in (0..20u32).step_by(seed_step).filter(|seed| seed % 16 != 5).chain([75]) {
        let mut sequence = Sequence::with_size(seed.into(), Some((500 + seed * 7, 420)));
        sequence.steps.truncate(pictures);
        let expected = encode(&sequence);
        for threads in [2, u32::MAX] {
            sequence.config.threads = threads;
            assert_eq!(encode(&sequence), expected, "seed {seed}, {threads} threads");
        }
    }
}
