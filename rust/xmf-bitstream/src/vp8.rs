//! VP8, as RFC 6386 describes it.

use crate::Size;

/// Returns the size of the pictures if a packet is a key frame, and `None` otherwise.
#[must_use]
pub fn key_frame_size(packet: &[u8]) -> Option<Size> {
    const START_CODE: [u8; 3] = [0x9D, 0x01, 0x2A];
    /// The two other bits are how to enlarge the picture, which no player does.
    const SIZE_MASK: u16 = 0x3FFF;

    let &[first, _, _, s0, s1, s2, w0, w1, h0, h1, ..] = packet else {
        return None;
    };
    let is_inter_frame = first & 1 != 0;
    let size = |bytes| u32::from(u16::from_le_bytes(bytes) & SIZE_MASK);
    let size = Size {
        width: size([w0, w1]),
        height: size([h0, h1]),
    };
    let is_valid = !is_inter_frame && [s0, s1, s2] == START_CODE && size.width > 0 && size.height > 0;
    is_valid.then_some(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_frames_have_a_size() {
        let packet = [0x10, 0, 0, 0x9D, 0x01, 0x2A, 0x80, 0x42, 0xE0, 0x81, 0];
        let size = Size {
            width: 640,
            height: 480,
        };
        assert_eq!(key_frame_size(&packet), Some(size));
        assert_eq!(key_frame_size(&packet[..9]), None);
        for position in [0, 3] {
            let mut other = packet;
            other[position] ^= 1;
            assert_eq!(key_frame_size(&other), None);
        }
    }
}
