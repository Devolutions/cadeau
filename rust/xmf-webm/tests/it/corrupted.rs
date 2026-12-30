//! Checks that corrupted recordings cause neither panics, nor endless loops, nor large outputs.

use std::io::Cursor;

use xmf_webm::{Reader, Recording, RemuxOptions};

use crate::files::comparable_recordings;

/// Small deterministic generator (SplitMix64).
pub(crate) struct Random(pub(crate) u64);

impl Random {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    pub(crate) fn below(&mut self, limit: usize) -> usize {
        usize::try_from(self.next() % limit as u64).expect("below a usize")
    }

    pub(crate) fn byte(&mut self) -> u8 {
        self.next().to_le_bytes()[0]
    }
}

/// Reads and remuxes a file that may be invalid, and checks the size of the result.
fn check(input: &[u8]) {
    if let Ok(mut reader) = Reader::new(Cursor::new(input)) {
        for time in [None, Some(90_000_000), Some(0), Some(u64::MAX)] {
            if let Some(time) = time {
                reader.seek(time).expect("only the input can make this fail");
            }
            // Frames can share bytes, but each of them has some.
            let mut len = 0;
            loop {
                match reader.next_frame() {
                    Ok(Some(packet)) => len += packet.frame.data.len(),
                    Ok(None) => break,
                    // Reading may continue after an error, but not forever.
                    Err(_) => len += 1,
                }
            }
            assert!(len <= input.len(), "{len} bytes from {}", input.len());
        }
    }

    let mut all_options = RemuxOptions::default();
    all_options.cues_first = true;
    all_options.keep_all = true;
    for options in [RemuxOptions::default(), all_options] {
        let Ok(recording) = Recording::parse_with(Cursor::new(input), options) else {
            continue;
        };
        if let Ok(output) = recording.remux(Cursor::new(Vec::new())) {
            // Each frame can start a cluster and have a cue point.
            let len = output.into_inner().len();
            assert!(len <= 1024 + 64 * input.len(), "{len} bytes from {}", input.len());
        }
    }
}

#[test]
fn any_byte_can_be_wrong() {
    for (_, input) in comparable_recordings() {
        let mut corrupted = input.clone();
        for (offset, original) in input.iter().copied().enumerate() {
            for value in [0x00, 0x01, 0x7F, 0x80, 0xFF, original ^ 0x01, original ^ 0x80] {
                corrupted[offset] = value;
                check(&corrupted);
            }
            corrupted[offset] = original;
        }
    }
}

#[test]
fn any_length_is_handled() {
    for (_, input) in comparable_recordings() {
        for len in 0..input.len() {
            check(&input[..len]);
        }
    }
}

#[test]
fn random_changes_are_handled() {
    let mut random = Random(1);
    for (_, input) in comparable_recordings() {
        for _ in 0..500 {
            let mut corrupted = input.clone();
            for _ in 0..=random.below(8) {
                let start = random.below(corrupted.len());
                let end = (start + random.below(16)).min(corrupted.len());
                match random.below(3) {
                    0 => corrupted[start] = random.byte(),
                    1 if corrupted.len() > 32 => {
                        corrupted.drain(start..end);
                    }
                    _ => {
                        let copy = corrupted[start..end].to_vec();
                        let target = random.below(corrupted.len());
                        corrupted.splice(target..target, copy);
                    }
                }
            }
            check(&corrupted);
        }
    }
}
