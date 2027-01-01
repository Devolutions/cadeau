use xmf_color::ChromaFormat;

use crate::checker::checking_threads;
use crate::{DecodeError, Picture, VideoCodec, VideoDecoder};

/// Finds the pictures of a file that are not like the previous ones.
#[derive(Debug)]
pub struct ChangeDetector {
    decoder: VideoDecoder,
    /// The last picture that changed, so that a slow change is also found.
    last: Option<KeptPicture>,
}

/// Copy of a picture.
#[derive(Debug)]
struct KeptPicture {
    width: u32,
    height: u32,
    bit_depth: u8,
    chroma: ChromaFormat,
    /// Rows without a distance between them.
    planes: [Vec<u8>; 3],
}

impl ChangeDetector {
    /// Largest difference of a block of 8x8 samples between two pictures that are the same, for 8 bits.
    ///
    /// An encoder improves a picture that is repeated, so it is never exactly the same. A pointer or a letter that appears
    /// makes at least 370, even when it is faint.
    const MAX_DIFFERENCE: u32 = 320;

    /// Creates a detector for one track.
    #[must_use]
    pub fn new(codec: VideoCodec) -> Self {
        Self {
            decoder: VideoDecoder::new(codec, checking_threads()),
            last: None,
        }
    }

    /// Decodes the next packet, and tells whether the picture changes. An error counts as a change.
    pub fn is_changed(&mut self, packet: &[u8]) -> bool {
        let mut is_changed = false;
        let result = self.check(packet, 0, |_, is_other| is_changed |= is_other);
        is_changed || result.is_err()
    }

    /// Decodes the next packet. `take` gets the time of each picture that this gives, and whether the picture changes.
    ///
    /// After an error, the next picture is always another one.
    pub(crate) fn check(
        &mut self,
        packet: &[u8],
        time_ns: u64,
        take: impl FnMut(u64, bool),
    ) -> Result<(), DecodeError> {
        if let Err(error) = self.decoder.decode(packet, time_ns) {
            while self.decoder.next_picture().is_some() {}
            self.last = None;
            return Err(error);
        }
        self.compare_pictures(take);
        Ok(())
    }

    /// Forgets all the packets, before a key frame, but not the last picture. `take` gets the pictures that the decoder still has.
    ///
    /// VP8 then gives an error for a key frame that is incomplete. Otherwise it does not, and shows something else.
    pub(crate) fn restart(&mut self, take: impl FnMut(u64, bool)) -> Result<(), DecodeError> {
        self.decoder.flush();
        self.compare_pictures(take);
        self.decoder.reset()
    }

    fn compare_pictures(&mut self, mut take: impl FnMut(u64, bool)) {
        while let Some(picture) = self.decoder.next_picture() {
            let planes = [0, 1, 2].map(|index| {
                let plane = picture.planes[index];
                (plane.data, plane.stride, plane_size(&picture, index))
            });
            let is_same = self.last.as_ref().is_some_and(|last| {
                let is_same_format = (last.width, last.height, last.bit_depth, last.chroma)
                    == (picture.width, picture.height, picture.bit_depth, picture.chroma);
                is_same_format
                    && planes
                        .iter()
                        .zip(&last.planes)
                        .all(|((data, stride, (width, _)), last)| {
                            is_same_plane(data, *stride, last, *width, picture.bit_depth, Self::MAX_DIFFERENCE)
                        })
            });
            take(picture.time_ns, !is_same);
            if !is_same {
                self.last = Some(KeptPicture {
                    width: picture.width,
                    height: picture.height,
                    bit_depth: picture.bit_depth,
                    chroma: picture.chroma,
                    planes: planes.map(|(data, stride, (width, height))| {
                        let rows = data.chunks(stride.max(1)).take(height);
                        rows.flat_map(|row| row.get(..width).unwrap_or(row)).copied().collect()
                    }),
                });
            }
        }
    }
}

/// Compares a plane with one whose rows of `width` bytes have no distance between them.
///
/// `max_difference` is for a block of 8x8 samples, for 8 bits.
pub(crate) fn is_same_plane(
    data: &[u8],
    stride: usize,
    last: &[u8],
    width: usize,
    bit_depth: u8,
    max_difference: u32,
) -> bool {
    if width == 0 {
        return true;
    }
    let is_wide = bit_depth > 8;
    let block_len = if is_wide { 16 } else { 8 };
    let max_difference = max_difference << bit_depth.saturating_sub(8);
    let mut differences = vec![0u32; width.div_ceil(block_len)];
    let rows = data.chunks(stride.max(1)).zip(last.chunks(width));
    for (index, (row, last)) in rows.enumerate() {
        let blocks = row
            .get(..width)
            .unwrap_or(row)
            .chunks(block_len)
            .zip(last.chunks(block_len));
        for (difference, (block, last)) in differences.iter_mut().zip(blocks) {
            *difference += if is_wide {
                let sample = |bytes: &[u8]| u16::from_ne_bytes([bytes[0], bytes[1]]);
                let samples = block.chunks_exact(2).zip(last.chunks_exact(2));
                samples
                    .map(|(a, b)| u32::from(sample(a).abs_diff(sample(b))))
                    .sum::<u32>()
            } else {
                block.iter().zip(last).map(|(a, b)| u32::from(a.abs_diff(*b))).sum()
            };
        }
        if index % 8 == 7 {
            if differences.iter().any(|difference| *difference > max_difference) {
                return false;
            }
            differences.fill(0);
        }
    }
    differences.iter().all(|difference| *difference <= max_difference)
}

/// Returns the length in bytes and the number of the rows of a plane.
fn plane_size(picture: &Picture<'_>, index: usize) -> (usize, usize) {
    let (half_width, half_height) = match picture.chroma {
        _ if index == 0 => (false, false),
        ChromaFormat::Monochrome => return (0, 0),
        ChromaFormat::I420 => (true, true),
        ChromaFormat::I422 => (true, false),
        ChromaFormat::I440 => (false, true),
        ChromaFormat::I444 => (false, false),
    };
    let size = |size: u32, is_half: bool| {
        let size = if is_half { size.div_ceil(2) } else { size };
        usize::try_from(size).unwrap_or(0)
    };
    let sample_len = if picture.bit_depth > 8 { 2 } else { 1 };
    (
        size(picture.width, half_width) * sample_len,
        size(picture.height, half_height),
    )
}
