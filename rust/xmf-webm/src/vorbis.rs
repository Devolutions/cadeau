//! How long the packets of Vorbis last, which only the headers of the stream tell.
//!
//! This follows the specification of Vorbis I. Integers start at the lowest bit of each byte.

const NS_PER_SECOND: u64 = 1_000_000_000;

/// What the headers tell about the packets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Modes {
    sample_rate: u32,
    /// The smallest number of samples of a packet.
    short_len: u32,
    /// How many samples a packet of each mode covers.
    block_lens: Vec<u32>,
}

impl Modes {
    /// Bits of a mode: whether its block is long, the type of its window and transform, which are 0, and its mapping.
    const LEN: usize = 1 + 16 + 16 + 8;
    /// Bits of the number of modes.
    const COUNT_LEN: usize = 6;
    const MAX_COUNT: usize = 1 << Self::COUNT_LEN;
    const MAX_MAPPING: u32 = 63;

    /// Reads the codec private data of a track.
    pub(crate) fn parse(private_data: &[u8]) -> Option<Self> {
        let (identification, setup) = split_headers(private_data)?;
        if !identification.starts_with(b"\x01vorbis") || !setup.starts_with(b"\x05vorbis") {
            return None;
        }
        let sample_rate = u32::from_le_bytes(identification.get(12..16)?.try_into().ok()?);
        let sizes = *identification.get(28)?;
        let (short, long) = (sizes & 15, sizes >> 4);
        if sample_rate == 0 || !(6..=13).contains(&short) || !(short..=13).contains(&long) {
            return None;
        }
        let to_len = |is_long| 1 << if is_long { long } else { short };
        Some(Self {
            sample_rate,
            short_len: to_len(false),
            block_lens: read_modes(setup)?.into_iter().map(to_len).collect(),
        })
    }

    /// Returns how many samples a packet covers from its first byte, or `None` if it is not valid. Half of them are also covered by
    /// the previous packet, or by the next one.
    fn block_len(&self, packet: &[u8]) -> Option<u32> {
        let first = *packet.first()?;
        let is_sound = first & 1 == 0;
        let last_mode = self.block_lens.len().checked_sub(1)?;
        let mode_mask = last_mode.checked_add(1)?.next_power_of_two() - 1;
        let mode = usize::from(first >> 1) & mode_mask;
        self.block_lens.get(mode).copied().filter(|_| is_sound)
    }

    /// Returns the duration of the sound that a packet completes, or `None` if it is not valid.
    ///
    /// It depends on the previous packet. Without it, this gives the shortest possible duration: packets that are too early stay in
    /// order, but those that are too late could come after the next block.
    pub(crate) fn packet_duration_ns(&self, previous: Option<&[u8]>, packet: &[u8]) -> Option<u64> {
        let len = self.block_len(packet)?;
        let previous_len = previous
            .and_then(|packet| self.block_len(packet))
            .unwrap_or(self.short_len);
        let samples = u64::from(previous_len / 4 + len / 4);
        Some(samples * NS_PER_SECOND / u64::from(self.sample_rate))
    }
}

/// Returns the first and the third headers. The one between them has the comments.
fn split_headers(private_data: &[u8]) -> Option<(&[u8], &[u8])> {
    let (count, mut rest) = private_data.split_first()?;
    if *count != 2 {
        return None;
    }
    let mut lens = [0; 2];
    for len in &mut lens {
        loop {
            let (byte, after) = rest.split_first()?;
            rest = after;
            *len += usize::from(*byte);
            if *byte != 255 {
                break;
            }
        }
    }
    let identification = rest.get(..lens[0])?;
    let setup = rest.get(lens[0].checked_add(lens[1])?..)?;
    Some((identification, setup))
}

/// Returns whether each mode has long blocks.
///
/// The modes are at the end of the setup header. What comes before is complex, so they are read from the end, as FFmpeg does: they
/// have many bits that are always 0, and their number is just before them.
fn read_modes(setup: &[u8]) -> Option<Vec<bool>> {
    let bit = |position: usize| setup.get(position / 8).map(|byte| byte >> (position % 8) & 1);
    let read = |position: usize, len: usize| {
        (0..len).try_fold(0, |value, index| {
            Some(value | u32::from(bit(position + index)?) << index)
        })
    };
    // The last bit is 1.
    let last_byte = setup.iter().rposition(|byte| *byte != 0)?;
    let end = last_byte * 8 + 7 - setup[last_byte].leading_zeros() as usize;

    let mut found = None;
    for count in 1..=Modes::MAX_COUNT {
        let Some(start) = end.checked_sub(count * Modes::LEN + Modes::COUNT_LEN) else {
            break;
        };
        let first_mode = start + Modes::COUNT_LEN;
        let is_mode = read(first_mode + 1, 32)? == 0 && read(first_mode + 33, 8)? <= Modes::MAX_MAPPING;
        if !is_mode {
            break;
        }
        if read(start, Modes::COUNT_LEN)? as usize + 1 == count {
            found = Some((first_mode, count));
        }
    }
    let (first_mode, count) = found?;
    (0..count)
        .map(|index| Some(bit(first_mode + index * Modes::LEN)? == 1))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes integers from the lowest bit.
    fn pack(values: &[(u32, usize)]) -> Vec<u8> {
        let bits: Vec<u8> = values
            .iter()
            .flat_map(|(value, len)| (0..*len).map(move |index| (value >> index & 1) as u8))
            .collect();
        let to_byte = |bits: &[u8]| bits.iter().rev().fold(0, |byte, bit| byte << 1 | bit);
        bits.chunks(8).map(to_byte).collect()
    }

    /// Codec private data at 48 kHz, with blocks of 256 and 2048 samples.
    fn private_data(modes: &[bool]) -> Vec<u8> {
        let mut identification = b"\x01vorbis\0\0\0\0\x02".to_vec();
        identification.extend_from_slice(&48_000u32.to_le_bytes());
        identification.extend_from_slice(&[0; 12]);
        identification.extend_from_slice(&[0xB8, 1]);
        let mut values = vec![(0b101, 3), (u32::try_from(modes.len() - 1).expect("a small number"), 6)];
        for is_long in modes {
            values.extend([(u32::from(*is_long), 1), (0, 32), (u32::from(*is_long), 8)]);
        }
        values.push((1, 1));
        let setup = [&b"\x05vorbis"[..], &pack(&values)].concat();
        let comments = [b'c'; 300];
        [&[2, 30, 255, 45], &identification[..], &comments, &setup].concat()
    }

    #[test]
    fn modes_are_read_from_the_end() {
        for modes in [&[false][..], &[false, true], &[true, false, true], &[true; 64]] {
            let expected: Vec<u32> = modes.iter().map(|is_long| if *is_long { 2048 } else { 256 }).collect();
            let found = Modes::parse(&private_data(modes)).expect("the headers are valid");
            assert_eq!(found.block_lens, expected);
        }
    }

    #[test]
    fn duration_depends_on_the_previous_packet() {
        let modes = Modes::parse(&private_data(&[false, true])).expect("the headers are valid");
        let to_ns = |samples: u64| Some(samples * NS_PER_SECOND / 48_000);
        let (short, long) = (&[0b1100u8][..], &[0b1110u8][..]);
        assert_eq!(modes.packet_duration_ns(None, long), to_ns(576));
        assert_eq!(modes.packet_duration_ns(Some(long), long), to_ns(1024));
        assert_eq!(modes.packet_duration_ns(Some(long), short), to_ns(576));
        assert_eq!(modes.packet_duration_ns(Some(short), short), to_ns(128));
        // Not sound.
        assert_eq!(modes.packet_duration_ns(None, &[1]), None);
        assert_eq!(modes.packet_duration_ns(None, &[]), None);
        let modes = Modes::parse(&private_data(&[true, false, true])).expect("the headers are valid");
        assert_eq!(modes.packet_duration_ns(None, &[3 << 1]), None);
    }

    #[test]
    fn damaged_headers_are_refused() {
        let data = private_data(&[false, true]);
        for len in 0..data.len() - 1 {
            assert_eq!(Modes::parse(&data[..len]), None, "{len}");
        }
        for index in 0..data.len() {
            for value in 0..=255 {
                let mut data = data.clone();
                data[index] = value;
                // This must not panic.
                let duration_ns = Modes::parse(&data).and_then(|modes| modes.packet_duration_ns(None, &[2]));
                assert!(duration_ns.unwrap_or(0) <= 4096 * NS_PER_SECOND);
            }
        }
    }
}
