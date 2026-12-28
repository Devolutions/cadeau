//! Writes small frames, for cases that encoders do not produce.

/// The largest class of motion vectors: components from 8193 to 16384, in 1/8 sample units.
const CLASS_10_BASE: u32 = 8193;

/// Writes the bits of a frame header.
#[derive(Default)]
struct BitWriter(Vec<bool>);

impl BitWriter {
    fn put(&mut self, value: u32, count: u32) -> &mut Self {
        self.0.extend((0..count).rev().map(|bit| (value >> bit) & 1 == 1));
        self
    }

    fn into_bytes(self) -> Vec<u8> {
        to_bytes(&self.0)
    }
}

fn to_bytes(bits: &[bool]) -> Vec<u8> {
    let byte = |bits: &[bool]| (0..8).fold(0, |byte, bit| (byte << 1) | u8::from(bits.get(bit) == Some(&true)));
    bits.chunks(8).map(byte).collect()
}

/// The arithmetic encoder of the compressed header and of the tiles.
struct BoolEncoder {
    /// Low end of the range, as a binary number. The range is aligned with its last 8 bits.
    low: Vec<bool>,
    range: u32,
}

impl BoolEncoder {
    fn new() -> Self {
        let mut encoder = Self {
            low: vec![false; 8],
            range: 255,
        };
        // Marker bit.
        encoder.put(false, 128);
        encoder
    }

    /// Writes a bit that is 0 with a probability of `probability` / 256.
    fn put(&mut self, bit: bool, probability: u32) {
        let split = 1 + (((self.range - 1) * probability) >> 8);
        if bit {
            self.add(split);
            self.range -= split;
        } else {
            self.range = split;
        }
        while self.range < 128 {
            self.range <<= 1;
            self.low.push(false);
        }
    }

    fn add(&mut self, value: u32) {
        let mut carry = value;
        for bit in self.low.iter_mut().rev() {
            if carry == 0 {
                break;
            }
            let sum = u32::from(*bit) + (carry & 1);
            *bit = sum & 1 == 1;
            carry = (carry >> 1) + (sum >> 1);
        }
    }

    fn put_all(&mut self, bits: &[bool], probabilities: &[u32]) {
        for (&bit, &probability) in bits.iter().zip(probabilities) {
            self.put(bit, probability);
        }
    }

    /// The data, followed by zeros, which a decoder reads as more bits that are 0.
    fn into_bytes(self) -> Vec<u8> {
        let mut bytes = to_bytes(&self.low);
        bytes.extend([0; 40]);
        bytes
    }
}

/// Adds the end of the frame header, the compressed header and the tile.
fn frame(mut header: BitWriter, compressed_header: &[u8], tile: &[u8]) -> Vec<u8> {
    let len = u32::try_from(compressed_header.len()).expect("small header");
    // Probabilities to use (2 bits), loop filter (10 bits).
    header.put(0, 2).put(0, 10);
    // Quantizer (11 bits), no segmentation, one tile.
    header.put(60, 8).put(0, 3).put(0, 1).put(0, 1).put(len, 16);
    [&header.into_bytes(), compressed_header, tile].concat()
}

/// A key frame of 8 x 8 pixels.
pub(crate) fn key_frame() -> Vec<u8> {
    let mut header = BitWriter::default();
    // Profile 0, key frame, shown, error resilient.
    header.put(0b10, 2).put(0, 2).put(0, 1).put(0, 1).put(1, 1).put(1, 1);
    // Sync code, colors, size, no other size for rendering.
    header.put(0x49_8342, 24).put(0, 4).put(7, 16).put(7, 16).put(0, 1);
    frame(header, &[0; 40], &[0; 40])
}

/// How a frame of a single 8 x 8 block is predicted.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Prediction {
    /// One motion vector.
    Single,
    /// One motion vector for the first 4 x 4 block, and none for the others.
    Split,
    /// Two references. The first one has no motion.
    Compound,
}

/// A frame of 8 x 8 pixels, predicted with a new motion vector, which replaces the reference 0.
///
/// The components of `motion` (row and column) are 0, or from 8193 to 16384 in absolute value.
pub(crate) fn inter_frame(prediction: Prediction, motion: [i32; 2]) -> Vec<u8> {
    let is_compound = matches!(prediction, Prediction::Compound);

    let mut header = BitWriter::default();
    // Profile 0, inter frame, shown, not error resilient, probabilities not reset, replaces reference 0.
    header
        .put(0b10, 2)
        .put(0, 2)
        .put(0, 1)
        .put(1, 1)
        .put(1, 1)
        .put(0, 1)
        .put(0, 2)
        .put(1, 8);
    // Uses the references 0, 1 and 2. The last one is "in the future", which allows two references per block.
    header
        .put(0, 4)
        .put(1, 3)
        .put(0, 1)
        .put(2, 3)
        .put(u32::from(is_compound), 1);
    // Size of the first reference, no other size for rendering, precise motion vectors, a fixed filter.
    header.put(1, 1).put(0, 1).put(1, 1).put(0, 3);
    // Probabilities neither saved nor adapted.
    header.put(0, 1).put(1, 1);

    let mut compressed = BoolEncoder::new();
    // Transforms of 4 x 4, no new coefficient probability.
    compressed.put_all(&[false; 3], &[128; 3]);
    // No new probability for: skip (3), inter modes (7 x 3), intra or inter (4).
    compressed.put_all(&[false; 28], &[252; 28]);
    if is_compound {
        // Two references for all the blocks.
        compressed.put_all(&[true, false], &[128; 2]);
    }

    // The probabilities are the default ones, for a block without neighbors.
    let mut tile = BoolEncoder::new();
    let is_split = matches!(prediction, Prediction::Split);
    tile.put_all(&[is_split; 3], if is_split { &[199, 122, 141] } else { &[199] });
    // No coefficients, inter prediction, first reference.
    tile.put_all(&[true, true, false], &[192, 9, if is_compound { 123 } else { 142 }]);
    // New motion vector.
    tile.put_all(&[true; 3], &[7, 166, 63]);
    if is_compound {
        put_motion(&mut tile, [0, 0]);
    }
    put_motion(&mut tile, motion);

    frame(header, &compressed.into_bytes(), &tile.into_bytes())
}

fn put_motion(tile: &mut BoolEncoder, motion: [i32; 2]) {
    let joint: &[bool] = match motion {
        [0, 0] => &[false],
        [0, _] => &[true, false],
        [_, 0] => &[true, true, false],
        _ => &[true; 3],
    };
    tile.put_all(joint, &[32, 64, 96]);

    let class_probabilities = [[224, 144, 192, 192, 192, 198, 245], [216, 128, 176, 176, 192, 198, 208]];
    for (component, class_probabilities) in motion.into_iter().zip(class_probabilities) {
        if component == 0 {
            continue;
        }
        let offset = component.unsigned_abs() - CLASS_10_BASE;
        assert!(offset < 8192, "motion vector too long: {component}");
        let bit = |index: u32| (offset >> index) & 1 == 1;
        tile.put(component < 0, 128);
        tile.put_all(&[true; 7], &class_probabilities);
        for (index, probability) in (3..).zip([136, 140, 148, 160, 176, 192, 224, 234, 234, 240]) {
            tile.put(bit(index), probability);
        }
        let fraction: &[bool] = match (bit(2), bit(1)) {
            (false, false) => &[false],
            (false, true) => &[true, false],
            (true, false) => &[true, true, false],
            (true, true) => &[true; 3],
        };
        tile.put_all(fraction, &[64, 96, 64]);
        tile.put(bit(0), 128);
    }
}

/// Motion vectors at the limits of what libvpx accepts, with whether it does.
pub(crate) const LONGEST_MOTIONS: [([i32; 2], bool); 9] = [
    ([16382, 0], true),
    ([16383, 0], false),
    ([16384, 0], false),
    ([-16383, 0], true),
    ([-16384, 0], false),
    ([0, 16382], true),
    ([0, 16383], false),
    ([0, -16383], true),
    ([0, -16384], false),
];
