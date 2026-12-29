use core::fmt;

use crate::codec::decoder::FrameDecoder;
use crate::error::{corrupt, DecodeError, Result};
use crate::frame::Frame;

/// Largest number of threads that a [`Decoder`] uses.
const MAX_THREADS: usize = 64;

/// Options of a [`Decoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoderConfig {
    /// Number of threads that decode a frame, the calling thread included. 0 is the same as 1.
    ///
    /// The threads only live during [`Decoder::decode`]. Narrow frames are always decoded on one thread.
    pub threads: usize,
    /// Largest accepted frame, in pixels (width × height).
    ///
    /// This bounds memory use, since a damaged header can ask for 65536 × 65536 pixels. The decoder keeps up to 8
    /// reference frames, and needs up to 6 bytes per pixel for each of them: half as much with 8 bits, and half as much
    /// again with 4:2:0 subsampling.
    pub max_frame_pixels: u64,
}

impl DecoderConfig {
    /// Default value of [`max_frame_pixels`](Self::max_frame_pixels): the limit of level 6.2, the highest VP9 level.
    ///
    /// It is enough for 8192 × 4352.
    pub const DEFAULT_MAX_FRAME_PIXELS: u64 = 35_651_584;
}

impl Default for DecoderConfig {
    fn default() -> Self {
        Self {
            threads: 1,
            max_frame_pixels: Self::DEFAULT_MAX_FRAME_PIXELS,
        }
    }
}

/// VP9 decoder.
///
/// It accepts all profiles: 8, 10 and 12 bits, with any chroma subsampling.
///
/// # Examples
///
/// ```
/// use xmf_vp9::{DecodeError, Decoder, DecoderConfig};
///
/// fn decode_all(packets: &[Vec<u8>]) -> Result<(), DecodeError> {
///     let mut decoder = Decoder::new(DecoderConfig {
///         threads: 4,
///         ..DecoderConfig::default()
///     });
///     for packet in packets {
///         decoder.decode(packet)?;
///         if let Some(frame) = decoder.next_frame() {
///             let [y, _u, _v] = frame.planes();
///             for row in y.rows() {
///                 // Use the samples.
/// #               let _ = row;
///             }
///         }
///     }
///     Ok(())
/// }
/// # decode_all(&[]).unwrap();
/// ```
pub struct Decoder {
    frames: FrameDecoder,
    /// The last frame shown. Kept once returned, until the next packet.
    output: Option<Frame>,
    /// Whether `next_frame` must return `output`.
    is_output_ready: bool,
}

impl Decoder {
    /// Creates a decoder. It allocates memory for frames only when it decodes.
    pub fn new(config: DecoderConfig) -> Self {
        Self {
            frames: FrameDecoder::new(config.threads.clamp(1, MAX_THREADS), config.max_frame_pixels),
            output: None,
            is_output_ready: false,
        }
    }

    /// Decodes a packet: a frame or a superframe, as stored in a WebM block or an IVF frame.
    ///
    /// Then call [`next_frame`](Self::next_frame). A packet gives at most one frame. Like libvpx, a superframe only
    /// gives its last frame, and gives nothing if that one is hidden.
    ///
    /// # Errors
    ///
    /// No frame is available after an error, even if the start of a superframe was decoded. If a frame could not be
    /// decoded, the next ones fail with [`DecodeError::KeyFrameRequired`] until a key frame or an intra-only frame.
    pub fn decode(&mut self, packet: &[u8]) -> Result<()> {
        self.is_output_ready = false;
        if packet.is_empty() {
            return Err(DecodeError::EmptyPacket);
        }
        // This also lets the next frame use the memory of this one, if it is not a reference.
        let buffers = self.output.take().map(Frame::into_buffers).unwrap_or_default();
        let mut shown = None;
        let mut rest = packet;
        match SuperframeIndex::parse(packet)? {
            Some(index) => {
                for size in index.frame_sizes() {
                    // As in libvpx, a size is only checked once the frames before it are decoded.
                    let data = rest.get(..size).ok_or(corrupt("invalid size in a superframe index"))?;
                    shown = self.frames.decode_frame(data)?.shown;
                    rest = &rest[size..];
                }
            }
            None => {
                // Several frames can follow each other without an index, with zeros between them.
                while !rest.is_empty() {
                    let decoded = self.frames.decode_frame(rest)?;
                    shown = decoded.shown;
                    rest = &rest[decoded.consumed..];
                    let padding = rest.iter().take_while(|&&byte| byte == 0).count();
                    rest = &rest[padding..];
                }
            }
        }
        if let Some(shown) = shown {
            self.output = Some(Frame::new(shown, buffers)?);
            self.is_output_ready = true;
        }
        Ok(())
    }

    /// Returns the frame of the last packet, if it has one to show and it was not returned yet.
    pub fn next_frame(&mut self) -> Option<&Frame> {
        if !self.is_output_ready {
            return None;
        }
        self.is_output_ready = false;
        self.output.as_ref()
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new(DecoderConfig::default())
    }
}

impl fmt::Debug for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder")
            .field("output", &self.output)
            .field("is_output_ready", &self.is_output_ready)
            .finish_non_exhaustive()
    }
}

/// Index at the end of a superframe (Annex B): the sizes of its frames.
struct SuperframeIndex<'a> {
    bytes_per_size: usize,
    sizes: &'a [u8],
}

impl<'a> SuperframeIndex<'a> {
    /// Returns `None` if the packet has no index.
    fn parse(packet: &'a [u8]) -> Result<Option<Self>> {
        let Some((&marker, before_marker)) = packet.split_last() else {
            return Ok(None);
        };
        if marker & 0xe0 != 0xc0 {
            return Ok(None);
        }
        let bytes_per_size = usize::from((marker >> 3) & 3) + 1;
        let sizes_len = bytes_per_size * (usize::from(marker & 7) + 1);
        // The marker is also in front of the sizes.
        let index = before_marker
            .len()
            .checked_sub(sizes_len + 1)
            .map(|start| &before_marker[start..]);
        match index {
            Some([first, sizes @ ..]) if *first == marker => Ok(Some(Self { bytes_per_size, sizes })),
            _ => Err(corrupt("invalid superframe index")),
        }
    }

    fn frame_sizes(&self) -> impl Iterator<Item = usize> + 'a {
        self.sizes.chunks_exact(self.bytes_per_size).map(|size| {
            // Little-endian, at most 4 bytes.
            size.iter()
                .rev()
                .fold(0, |value, &byte| (value << 8) | usize::from(byte))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_buffers_of_another_size_are_freed() {
        // The first packet of an IVF file, a key frame.
        let key_frame = |ivf: &'static [u8]| {
            let len = u32::from_le_bytes([ivf[32], ivf[33], ivf[34], ivf[35]]);
            &ivf[44..][..usize::try_from(len).expect("small packet")]
        };
        let large = key_frame(include_bytes!("../tests/data/i422-10bit.ivf"));
        let small = key_frame(include_bytes!("../tests/data/i420-12bit.ivf"));
        let mut decoder = Decoder::new(DecoderConfig::default());
        let mut capacity = |packet| {
            decoder.decode(packet).expect("the packet is valid");
            decoder.next_frame().expect("the frame is shown").capacity()
        };
        assert_eq!(capacity(large), 66 * 50 * 2 * 2);
        assert_eq!(capacity(small), 66 * 50 * 2 * 3 / 2);
    }

    fn frame_sizes(packet: &[u8]) -> Result<Option<Vec<usize>>> {
        Ok(SuperframeIndex::parse(packet)?.map(|index| index.frame_sizes().collect()))
    }

    #[test]
    fn superframe_index_gives_frame_sizes() {
        // Two frames, one byte per size.
        assert_eq!(frame_sizes(&[1, 2, 3, 4, 5, 0xc1, 3, 2, 0xc1]), Ok(Some(vec![3, 2])));
        // One frame, three bytes per size.
        assert_eq!(frame_sizes(&[0xd0, 1, 2, 3, 0xd0]), Ok(Some(vec![0x03_0201])));
    }

    #[test]
    fn packet_without_marker_has_no_index() {
        assert_eq!(frame_sizes(&[1, 2, 3]), Ok(None));
        assert_eq!(frame_sizes(&[0xc1, 1, 1, 0xe1]), Ok(None));
    }

    #[test]
    fn damaged_superframe_index_is_an_error() {
        // The packet is too short, then the first marker differs.
        assert!(frame_sizes(&[0xc1]).is_err());
        assert!(frame_sizes(&[9, 9, 0xc1]).is_err());
        assert!(frame_sizes(&[1, 2, 0xc0, 1, 1, 0xc1]).is_err());
    }
}
