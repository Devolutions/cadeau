//! Random numbers, and random damage.

/// Small deterministic generator (SplitMix64).
#[derive(Debug, Clone)]
pub struct Random(u64);

impl Random {
    /// Starts from a seed.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// Returns any number.
    pub fn number(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }

    /// Returns a number below `limit`, or 0 if the limit is 0.
    pub fn below(&mut self, limit: usize) -> usize {
        usize::try_from(self.number() % (limit as u64).max(1)).unwrap_or(0)
    }

    /// Returns any byte.
    pub fn byte(&mut self) -> u8 {
        self.number().to_le_bytes()[0]
    }
}

/// Values that are at the limits of the integers of the formats.
const LIMITS: [&[u8]; 8] = [
    &[0; 4],
    &[0; 8],
    &[0xFF; 4],
    &[0xFF; 8],
    &[0x7F, 0xFF, 0xFF, 0xFF],
    &[0xFF, 0xFF, 0xFF, 0x7F],
    &[0x80, 0, 0, 0],
    &[1, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
];

/// How many bytes are more important than the next ones, at the start of a packet.
const START_LEN: usize = 48;

/// Changes an input at a few places.
///
/// `starts` are the positions of the packets, whose first bytes change more often. `other` is an input for the same target.
pub fn damage(random: &mut Random, data: &mut Vec<u8>, starts: &[usize], other: &[u8]) {
    for _ in 0..=random.below(5) {
        if data.is_empty() {
            data.push(random.byte());
        }
        let start = match starts {
            [] => None,
            _ if random.below(2) == 0 => None,
            _ => Some(starts[random.below(starts.len())] + random.below(START_LEN)),
        };
        let at = start.unwrap_or_else(|| random.below(data.len())).min(data.len() - 1);
        let len = (1 << random.below(9)).min(data.len() - at);
        match random.below(12) {
            0..=3 => data[at] ^= 1 << random.below(8),
            4 => data[at] = random.byte(),
            5 => data[at] = [0, 1, 0x7F, 0x80, 0xFF, 0xFE][random.below(6)],
            6 => {
                let value = LIMITS[random.below(LIMITS.len())];
                data[at..]
                    .iter_mut()
                    .zip(value)
                    .for_each(|(byte, value)| *byte = *value);
            }
            7 => drop(data.drain(at..at + len)),
            8 => {
                let copy = data[at..at + len].to_vec();
                let target = random.below(data.len());
                data.splice(target..target, copy);
            }
            9 => data[at..at + len].iter_mut().for_each(|byte| *byte = random.byte()),
            10 if random.below(4) == 0 => data.truncate(at),
            _ => {
                // The start of one input, and the end of another one.
                let from = random.below(other.len() + 1);
                if random.below(4) == 0 {
                    data.truncate(at);
                    data.extend_from_slice(&other[from..]);
                } else {
                    data.splice(at..at + len, other[from..].iter().copied().take(len));
                }
            }
        }
    }
}
