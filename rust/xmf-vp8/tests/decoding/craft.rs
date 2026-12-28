//! Makes streams with all the features of the format, even those that no encoder uses.
//!
//! The frame headers are valid. The modes and the coefficients are random bits, which are always valid.

use crate::media::Random;

/// Arithmetic encoder.
struct BoolWriter {
    data: Vec<u8>,
    low: u32,
    range: u32,
    /// Bits to shift before a byte is complete, negated.
    count: i32,
}

impl BoolWriter {
    fn new() -> Self {
        Self {
            data: Vec::new(),
            low: 0,
            range: 255,
            count: -24,
        }
    }

    fn write(&mut self, bit: bool, probability: u8) {
        let split = 1 + (((self.range - 1) * u32::from(probability)) >> 8);
        if bit {
            self.low += split;
            self.range -= split;
        } else {
            self.range = split;
        }
        while self.range < 128 {
            self.range <<= 1;
            if self.low >> 31 == 1 {
                self.carry();
            }
            self.low <<= 1;
            self.count += 1;
            if self.count == 0 {
                self.data.push(self.low.to_be_bytes()[0]);
                self.low &= 0x00ff_ffff;
                self.count = -8;
            }
        }
    }

    fn carry(&mut self) {
        for byte in self.data.iter_mut().rev() {
            *byte = byte.wrapping_add(1);
            if *byte != 0 {
                break;
            }
        }
    }

    fn flag(&mut self, bit: bool) {
        self.write(bit, 128);
    }

    fn literal(&mut self, value: usize, bits: u32) {
        for bit in (0..bits).rev() {
            self.flag(value >> bit & 1 == 1);
        }
    }

    /// Writes a flag, then a random number and its sign if the flag is set.
    fn optional_signed(&mut self, random: &mut Random, bits: u32) {
        let is_present = random.one_in(2);
        self.flag(is_present);
        if is_present {
            self.literal(random.below(1 << bits), bits);
            self.flag(random.one_in(2));
        }
    }

    fn finish(mut self) -> Vec<u8> {
        for _ in 0..32 {
            self.flag(false);
        }
        self.data
    }
}

/// Makes a stream of a few small frames, with at most `max_size` pixels in each direction.
pub(crate) fn stream(random: &mut Random, max_size: usize) -> Vec<Vec<u8>> {
    let mut size = (1 + random.below(max_size), 1 + random.below(max_size));
    let version = random.below(4);
    (0..2 + random.below(12))
        .map(|index| {
            let is_key_frame = index == 0 || random.one_in(12);
            if is_key_frame && index > 0 && random.one_in(3) {
                size = (1 + random.below(max_size), 1 + random.below(max_size));
            }
            let version = if random.one_in(20) { random.below(8) } else { version };
            frame(random, size, version, is_key_frame, index == 0)
        })
        .collect()
}

/// The first frame is complete, because decoders refuse the stream otherwise. The others can have too little data.
fn frame(random: &mut Random, size: (usize, usize), version: usize, is_key_frame: bool, is_first: bool) -> Vec<u8> {
    let mut writer = BoolWriter::new();
    if is_key_frame {
        writer.literal(random.below(4), 2);
    }

    let has_segmentation = random.one_in(2);
    writer.flag(has_segmentation);
    if has_segmentation {
        let (must_update_map, must_update_data) = (random.one_in(2), random.one_in(2));
        writer.flag(must_update_map);
        writer.flag(must_update_data);
        if must_update_data {
            writer.flag(random.one_in(2));
            for bits in [7, 7, 7, 7, 6, 6, 6, 6] {
                writer.optional_signed(random, bits);
            }
        }
        if must_update_map {
            for _ in 0..3 {
                let is_present = random.one_in(2);
                writer.flag(is_present);
                if is_present {
                    writer.literal(random.below(256), 8);
                }
            }
        }
    }

    // Loop filter: type, level, sharpness, deltas.
    writer.flag(random.one_in(2));
    writer.literal(if random.one_in(6) { 0 } else { random.below(64) }, 6);
    writer.literal(if random.one_in(2) { 0 } else { random.below(8) }, 3);
    let has_deltas = random.one_in(2);
    writer.flag(has_deltas);
    if has_deltas {
        let must_update_deltas = random.one_in(2);
        writer.flag(must_update_deltas);
        if must_update_deltas {
            for _ in 0..8 {
                writer.optional_signed(random, 6);
            }
        }
    }

    let partition_count_log2 = random.below(4);
    writer.literal(partition_count_log2, 2);

    // Low quantizers are more frequent, because pictures saturate with the high ones.
    writer.literal(random.below(128) >> random.below(6), 7);
    for _ in 0..5 {
        if random.one_in(4) {
            writer.optional_signed(random, 4);
        } else {
            writer.flag(false);
        }
    }

    if !is_key_frame {
        let updates = [random.one_in(4), random.one_in(4)];
        updates.iter().for_each(|&update| writer.flag(update));
        for update in updates {
            if !update {
                // 3 is not valid.
                writer.literal(if random.one_in(100) { 3 } else { random.below(3) }, 2);
            }
        }
        writer.flag(random.one_in(2));
        writer.flag(random.one_in(2));
    }
    writer.flag(random.one_in(2));
    if !is_key_frame {
        writer.flag(!random.one_in(4));
    }

    let update_one_in = if random.one_in(3) { 20 } else { 10_000 };
    for &probability in COEF_UPDATE_PROBS {
        let must_update = random.one_in(update_one_in);
        writer.write(must_update, probability);
        if must_update {
            writer.literal(random.below(256), 8);
        }
    }

    // The skip probability, then the modes.
    let (width, height) = size;
    let mb_count = width.div_ceil(16) * height.div_ceil(16);
    let must_be_complete = is_first || !random.one_in(5);
    writer.flag(random.one_in(2));
    for _ in 0..if must_be_complete {
        500 * (mb_count + 1)
    } else {
        random.below(200)
    } {
        writer.flag(random.one_in(2));
    }
    let first_partition = writer.finish();

    let is_shown = !random.one_in(8);
    let tag = usize::from(!is_key_frame) | version << 1 | usize::from(is_shown) << 4 | first_partition.len() << 5;
    let mut packet = tag.to_le_bytes()[..3].to_vec();
    if is_key_frame {
        packet.extend([0x9d, 0x01, 0x2a]);
        for size in [width, height] {
            // With random scaling bits.
            packet.extend(&(size | random.below(4) << 14).to_le_bytes()[..2]);
        }
    }
    packet.extend(first_partition);

    let partitions: Vec<Vec<u8>> = (0..1 << partition_count_log2)
        .map(|_| {
            let len = if must_be_complete {
                800 * mb_count
            } else {
                1 + random.below(300)
            };
            (0..len).map(|_| random.byte()).collect()
        })
        .collect();
    for partition in &partitions[1..] {
        packet.extend(&partition.len().to_le_bytes()[..3]);
    }
    packet.extend(partitions.concat());
    packet
}

/// Probability that a frame header updates each coefficient probability.
#[rustfmt::skip]
const COEF_UPDATE_PROBS: &[u8] = &[
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 176, 246, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    223, 241, 252, 255, 255, 255, 255, 255, 255, 255, 255, 249, 253, 253, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 244, 252, 255, 255, 255, 255, 255, 255, 255, 255, 234, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    253, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 246, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    239, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 248, 254, 255, 255, 255, 255, 255, 255, 255, 255, 251, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    251, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 254, 253, 255, 254, 255, 255, 255, 255, 255, 255, 250, 255, 254, 255, 254, 255, 255, 255, 255, 255, 255,
    254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    217, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 225, 252, 241, 253, 255, 255, 254, 255, 255, 255, 255,
    234, 250, 241, 250, 253, 255, 253, 254, 255, 255, 255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    223, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255, 238, 253, 254, 254, 255, 255, 255, 255, 255, 255, 255,
    255, 248, 254, 255, 255, 255, 255, 255, 255, 255, 255, 249, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 253, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    247, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255, 252, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    253, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 254, 253, 255, 255, 255, 255, 255, 255, 255, 255, 250, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    186, 251, 250, 255, 255, 255, 255, 255, 255, 255, 255, 234, 251, 244, 254, 255, 255, 255, 255, 255, 255, 255,
    251, 251, 243, 253, 254, 255, 254, 255, 255, 255, 255, 255, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    236, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255, 251, 253, 253, 254, 254, 255, 255, 255, 255, 255, 255,
    255, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255, 254, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    254, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    248, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 250, 254, 252, 254, 255, 255, 255, 255, 255, 255, 255,
    248, 254, 249, 253, 255, 255, 255, 255, 255, 255, 255, 255, 253, 253, 255, 255, 255, 255, 255, 255, 255, 255,
    246, 253, 253, 255, 255, 255, 255, 255, 255, 255, 255, 252, 254, 251, 254, 254, 255, 255, 255, 255, 255, 255,
    255, 254, 252, 255, 255, 255, 255, 255, 255, 255, 255, 248, 254, 253, 255, 255, 255, 255, 255, 255, 255, 255,
    253, 255, 254, 254, 255, 255, 255, 255, 255, 255, 255, 255, 251, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    245, 251, 254, 255, 255, 255, 255, 255, 255, 255, 255, 253, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 251, 253, 255, 255, 255, 255, 255, 255, 255, 255, 252, 253, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 252, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    249, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 253, 255, 255, 255, 255, 255, 255, 255, 255, 250, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    254, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
];
