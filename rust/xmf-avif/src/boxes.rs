//! Reads the boxes, which are never larger than what holds them.

use crate::error::{DecodeError, Result};

/// Four letters that tell what a box, an item or a brand is.
pub(crate) type Kind = [u8; 4];

/// A box, without its header.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Element<'a> {
    pub(crate) kind: Kind,
    pub(crate) data: Reader<'a>,
}

/// Bytes that are not read yet.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Reader<'a>(pub(crate) &'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        if len > self.0.len() {
            return Err(DecodeError::Truncated);
        }
        let (bytes, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(bytes)
    }

    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (bytes, rest) = self.0.split_first_chunk().ok_or(DecodeError::Truncated)?;
        self.0 = rest;
        Ok(*bytes)
    }

    pub(crate) fn u8(&mut self) -> Result<u8> {
        self.array().map(|[byte]| byte)
    }

    pub(crate) fn u16(&mut self) -> Result<u16> {
        self.array().map(u16::from_be_bytes)
    }

    pub(crate) fn u32(&mut self) -> Result<u32> {
        self.array().map(u32::from_be_bytes)
    }

    /// Reads a number of 16 or 32 bits. Many boxes have both, for numbers and for items.
    pub(crate) fn number(&mut self, is_long: bool) -> Result<u32> {
        if is_long {
            self.u32()
        } else {
            self.u16().map(u32::from)
        }
    }

    /// Reads a number with up to 8 bytes.
    pub(crate) fn sized_number(&mut self, len: usize) -> Result<u64> {
        Ok(self
            .bytes(len)?
            .iter()
            .fold(0, |value, byte| value << 8 | u64::from(*byte)))
    }

    /// Version and flags, at the start of many boxes.
    pub(crate) fn version(&mut self) -> Result<(u8, u32)> {
        let [version, a, b, c] = self.array()?;
        Ok((version, u32::from_be_bytes([0, a, b, c])))
    }

    /// Reads the next box.
    pub(crate) fn element(&mut self) -> Result<Element<'a>> {
        let all = *self;
        let short_len = self.u32()?;
        let kind = self.array()?;
        let len = match short_len {
            // Until the end.
            0 => all.0.len(),
            1 => usize::try_from(self.sized_number(8)?).map_err(|_| DecodeError::Truncated)?,
            // At least 32 bits on the platforms that we have.
            len => len as usize,
        };
        let header_len = all.0.len() - self.0.len();
        let data_len = len
            .checked_sub(header_len)
            .ok_or(DecodeError::Corrupt("a box is too short"))?;
        Ok(Element {
            kind,
            data: Self(self.bytes(data_len)?),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_stay_inside_of_the_others() {
        let kinds = |bytes: &'static [u8]| {
            let mut reader = Reader(bytes);
            let mut found = Vec::new();
            while !reader.is_empty() {
                found.push(reader.element().map(|element| (element.kind, element.data.0)));
                if matches!(found.last(), Some(Err(_))) {
                    break;
                }
            }
            found
        };
        assert_eq!(
            kinds(b"\0\0\0\x09free!\0\0\0\x01mdat\0\0\0\0\0\0\0\x12ab\0\0\0\0skiprest"),
            [
                Ok((*b"free", &b"!"[..])),
                Ok((*b"mdat", b"ab")),
                Ok((*b"skip", b"rest"))
            ]
        );
        assert_eq!(kinds(b"\0\0\0\x0afree!"), [Err(DecodeError::Truncated)]);
        assert_eq!(
            kinds(b"\0\0\0\x07free!"),
            [Err(DecodeError::Corrupt("a box is too short"))]
        );
        assert_eq!(
            kinds(b"\0\0\0\x01free\0\0\0\0\0\0\0\x0f!"),
            [Err(DecodeError::Corrupt("a box is too short"))]
        );
        assert_eq!(
            kinds(b"\0\0\0\x01free\xff\xff\xff\xff\xff\xff\xff\xff!"),
            [Err(DecodeError::Truncated)]
        );
    }
}
