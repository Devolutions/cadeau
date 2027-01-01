/// Random numbers (xorshift).
#[derive(Debug, Clone)]
pub struct Random(pub u64);

impl Random {
    /// A number below `limit`.
    pub fn below(&mut self, limit: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 32) % u64::from(limit)) as u32
    }

    pub fn between(&mut self, min: i32, max: i32) -> i32 {
        min + self.below((max - min + 1) as u32) as i32
    }

    /// True this many times out of 100.
    pub fn chance(&mut self, percent: u32) -> bool {
        self.below(100) < percent
    }
}

/// Writes the content of a NAL unit.
#[derive(Debug, Clone, Default)]
pub struct Bits {
    pub bytes: Vec<u8>,
    /// Number of bits, the last byte being filled with zeros.
    count: usize,
}

impl Bits {
    pub fn put(&mut self, value: u32, count: u32) {
        for bit in (0..count).rev() {
            if self.count % 8 == 0 {
                self.bytes.push(0);
            }
            let last = self.bytes.last_mut().expect("a byte was added");
            *last |= ((value >> bit & 1) as u8) << (7 - self.count % 8);
            self.count += 1;
        }
    }

    pub fn flag(&mut self, value: bool) {
        self.put(value.into(), 1);
    }

    /// `ue(v)`.
    pub fn unsigned(&mut self, value: u32) {
        let len = 32 - (value + 1).leading_zeros();
        self.put(0, len - 1);
        self.put(value + 1, len);
    }

    /// `se(v)`.
    pub fn signed(&mut self, value: i32) {
        self.unsigned(if value > 0 {
            2 * value as u32 - 1
        } else {
            2 * value.unsigned_abs()
        });
    }

    /// Fills the last byte.
    pub fn align(&mut self, with: bool) {
        let count = (self.count as u32).wrapping_neg() % 8;
        self.put(if with { (1 << count) - 1 } else { 0 }, count);
    }

    pub fn end(&mut self) {
        self.flag(true);
        self.align(false);
    }

    /// A NAL unit with this content, after a start code.
    pub fn to_unit(&self, header: u8) -> Vec<u8> {
        let mut unit = vec![0, 0, 1, header];
        let mut zeros = 0;
        for &byte in &self.bytes {
            if zeros >= 2 && byte <= 3 {
                unit.push(3);
                zeros = 0;
            }
            unit.push(byte);
            zeros = if byte == 0 { zeros + 1 } else { 0 };
        }
        unit
    }
}
