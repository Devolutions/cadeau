//! Reads the size of the pictures in a sequence parameter set.

const MACROBLOCK: usize = 16;
/// More than any level of H.264 has.
const MAX_LEN: usize = 1 << 16;
/// The profiles whose parameter sets also describe the format of the samples.
const PROFILES_WITH_FORMAT: [u8; 13] = [44, 83, 86, 100, 110, 118, 122, 128, 134, 135, 138, 139, 244];
const CHROMA_444: u32 = 3;
/// The most pictures that the order of a parameter set can describe.
const MAX_CYCLE: u32 = 255;

/// The width and height that are coded, without the cropping. `unit` has its header of one byte.
pub(crate) fn coded_size(unit: &[u8]) -> Option<(usize, usize)> {
    let mut bits = Bits::new(unit.get(1..)?);
    let profile = u8::try_from(bits.read(8)?).ok()?;
    // The constraints and the level.
    bits.read(16)?;
    bits.number()?;
    if PROFILES_WITH_FORMAT.contains(&profile) {
        skip_format(&mut bits)?;
    }
    bits.number()?;
    skip_order(&mut bits)?;
    // The number of references, and whether numbers can be missing.
    bits.number()?;
    bits.read(1)?;
    let [columns, rows] = [bits.number()?, bits.number()?];
    let has_only_frames = bits.read(1)? == 1;

    let len = |blocks: u32| (usize::try_from(blocks).ok()? + 1).checked_mul(MACROBLOCK);
    // The rows are those of a field otherwise.
    let (width, height) = (
        len(columns)?,
        len(rows)?.checked_mul(if has_only_frames { 1 } else { 2 })?,
    );
    (width <= MAX_LEN && height <= MAX_LEN).then_some((width, height))
}

/// The format of the chroma, the bits per sample and the scaling lists.
fn skip_format(bits: &mut Bits<'_>) -> Option<()> {
    let chroma = bits.number()?;
    if chroma == CHROMA_444 {
        bits.read(1)?;
    }
    bits.number()?;
    bits.number()?;
    bits.read(1)?;
    if bits.read(1)? == 1 {
        for list in 0..if chroma == CHROMA_444 { 12 } else { 8 } {
            if bits.read(1)? == 1 {
                skip_scaling_list(bits, if list < 6 { 16 } else { 64 })?;
            }
        }
    }
    Some(())
}

/// A list ends early when the next scale would be zero.
fn skip_scaling_list(bits: &mut Bits<'_>, len: usize) -> Option<()> {
    let mut scale = 8u8;
    for _ in 0..len {
        // Only the low 8 bits count.
        scale = scale.wrapping_add(bits.signed_number()?.to_le_bytes()[0]);
        if scale == 0 {
            break;
        }
    }
    Some(())
}

/// How the order of the pictures is coded.
fn skip_order(bits: &mut Bits<'_>) -> Option<()> {
    match bits.number()? {
        0 => {
            bits.number()?;
        }
        1 => {
            bits.read(1)?;
            bits.number()?;
            bits.number()?;
            let cycle = bits.number().filter(|&cycle| cycle <= MAX_CYCLE)?;
            for _ in 0..cycle {
                bits.number()?;
            }
        }
        _ => {}
    }
    Some(())
}

/// The bits of a unit, from the highest one of each byte.
struct Bits<'a> {
    bytes: &'a [u8],
    /// The zeros before the next byte. A 3 after two of them is not part of the data.
    zeros: usize,
    byte: u8,
    left: u32,
}

impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            zeros: 0,
            byte: 0,
            left: 0,
        }
    }

    fn next_byte(&mut self) -> Option<u8> {
        let (&byte, rest) = self.bytes.split_first()?;
        self.bytes = rest;
        if self.zeros >= 2 && byte == 3 {
            self.zeros = 0;
            return self.next_byte();
        }
        self.zeros = if byte == 0 { self.zeros + 1 } else { 0 };
        Some(byte)
    }

    /// Reads up to 32 bits.
    fn read(&mut self, count: u32) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            if self.left == 0 {
                self.byte = self.next_byte()?;
                self.left = 8;
            }
            self.left -= 1;
            value = value << 1 | u32::from(self.byte >> self.left & 1);
        }
        Some(value)
    }

    /// Reads an Exp-Golomb code.
    fn number(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.read(1)? == 0 {
            zeros += 1;
            if zeros == 32 {
                return None;
            }
        }
        Some((1u32 << zeros) - 1 + self.read(zeros)?)
    }

    /// Reads a code whose numbers are 0, 1, -1, 2, -2 and so on.
    fn signed_number(&mut self) -> Option<i64> {
        let number = i64::from(self.number()?);
        Some(if number % 2 == 1 { number / 2 + 1 } else { -(number / 2) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes bits as a unit, with the bytes that avoid a start code.
    fn unit(fields: &str) -> Vec<u8> {
        let mut bits: Vec<u8> = fields
            .bytes()
            .filter(|bit| *bit != b' ')
            .map(|bit| bit - b'0')
            .collect();
        bits.push(1);
        bits.resize(bits.len().next_multiple_of(8), 0);
        let mut unit = vec![0x67];
        for byte in bits
            .chunks_exact(8)
            .map(|bits| bits.iter().fold(0, |byte, bit| byte << 1 | bit))
        {
            if unit.ends_with(&[0, 0]) && byte <= 3 {
                unit.push(3);
            }
            unit.push(byte);
        }
        unit
    }

    fn number(value: u32) -> String {
        let len = (value + 1).ilog2() as usize;
        format!("{}{:b}", "0".repeat(len), value + 1)
    }

    #[test]
    fn all_fields_before_the_size_are_skipped() {
        let size = |rows, frames| format!("1 0 {} {} {frames} 1 0 0", number(119), number(rows));
        let baseline = format!("01000010 11000000 00011110 1 1 1 1 {}", size(67, 1));
        assert_eq!(coded_size(&unit(&baseline)), Some((1920, 1088)));
        let fields = format!("01001101 00000000 00011110 1 1 1 1 {}", size(33, 0));
        assert_eq!(coded_size(&unit(&fields)), Some((1920, 1088)));

        // The order of type 1 with a cycle of 2, and the zeros that need another byte.
        let order = format!("010 0 1 {} {} 1 010", number(70000), number(2));
        let ordered = format!("01000010 00000000 00000000 {} 1 {order} {}", number(127), size(67, 1));
        assert!(unit(&ordered).windows(3).any(|bytes| bytes == [0, 0, 3]));
        assert_eq!(coded_size(&unit(&ordered)), Some((1920, 1088)));

        // 4:4:4 with 12 lists: one that ends early, a whole one, and others that are not there.
        let end = number(16); // It is -8.
        let lists = format!("1 {end} 1 {} 0000000000", "1".repeat(16));
        let high = format!(
            "11110100 00000000 00011110 1 {} 0 1 1 0 1 {lists} 1 1 1 {}",
            number(3),
            size(67, 1)
        );
        assert_eq!(coded_size(&unit(&high)), Some((1920, 1088)));
    }

    #[test]
    fn damaged_sets_have_no_size() {
        let fields = format!(
            "01000010 11000000 00011110 1 1 1 1 1 0 {} {} 1",
            number(119),
            number(67)
        );
        let whole = unit(&fields);
        assert_eq!(coded_size(&whole), Some((1920, 1088)));
        assert!((0..whole.len() - 1).all(|len| coded_size(&whole[..len]).is_none()));
        assert_eq!(coded_size(&[0; 100]), None);
        let huge = format!("01000010 11000000 00011110 1 1 1 1 1 0 {} 1 1", number(5000));
        assert_eq!(coded_size(&unit(&huge)), None);
    }
}
