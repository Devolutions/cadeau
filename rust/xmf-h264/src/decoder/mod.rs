//! The decoder. It follows the structure of the stream, from the NAL units to the samples:
//!
//! - [`stream`] decodes the pictures one after the other. It uses [`nal`], [`sets`], [`slice_header`], [`references`] and
//!   [`order`].
//! - [`mod@slice`] decodes the macroblocks of a slice, with [`residual`] and [`inter`]. [`syntax`] hides how they are coded:
//!   [`cavlc`] or [`cabac`].
//! - [`samples`] has what depends on the number of bits of the samples.
//! - [`deblock`] filters the picture once it is complete.

mod access_units;
mod bits;
mod cabac;
mod cavlc;
mod compensate;
mod deblock;
mod deep;
mod direct;
mod factors;
mod inter;
mod intra;
mod macroblock;
mod nal;
mod order;
mod picture;
mod references;
mod residual;
mod samples;
mod sets;
mod slice;
mod slice_groups;
mod slice_header;
mod stream;
mod syntax;
mod vectors;
mod weight;

use core::fmt;

pub use access_units::{access_units, AccessUnits};
pub(crate) use order::Output;
pub(crate) use picture::Picture;
pub use samples::ChromaFormat;
pub(crate) use samples::Planes;
pub use sets::ColorInfo;

use crate::error::{DecodeError, Result};
use crate::frame::Frame;
use stream::StreamDecoder;

/// Options of a [`Decoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecoderConfig {
    /// Largest accepted picture, in pixels (width × height, before cropping).
    ///
    /// This bounds memory use, since a damaged header can ask for 65536 × 65536 pixels. The decoder keeps up to 16
    /// reference pictures and up to 16 pictures that wait to be shown. It needs about 2 bytes per pixel for each of them.
    pub max_frame_pixels: u64,
    /// Whether each frame is ready as soon as its packet is decoded, as remote desktops and calls need.
    ///
    /// Many encoders never reorder their frames, but do not say so in the stream. The decoder then has to wait for up to
    /// 16 other frames, unless this is set. The frames come in decoding order. If the stream does reorder them, those
    /// that should have been shown before another one that is already given have [`Frame::is_late`]. A player that keeps
    /// the latest picture on the screen can ignore them.
    pub low_delay: bool,
    /// Whether the frames can have any chroma format, and more than 8 bits per sample.
    ///
    /// Otherwise, every frame is in 4:2:0 with 8 bits, and the other streams fail with [`DecodeError::Unsupported`]. Look at
    /// [`Frame::chroma_format`] and [`Frame::bit_depths`] if this is set. This needs the feature `chroma-formats`, or
    /// `deep-color` for samples of more than 8 bits. Without this option, these features only add streams in 4:0:0.
    pub any_format: bool,
}

impl DecoderConfig {
    /// Default value of [`max_frame_pixels`](Self::max_frame_pixels): the limit of level 6.2, the highest H.264 level.
    ///
    /// It is enough for 8192 × 4352.
    pub const DEFAULT_MAX_FRAME_PIXELS: u64 = 35_651_584;
}

impl Default for DecoderConfig {
    fn default() -> Self {
        Self {
            max_frame_pixels: Self::DEFAULT_MAX_FRAME_PIXELS,
            low_delay: false,
            any_format: false,
        }
    }
}

/// H.264 decoder.
///
/// It accepts progressive streams of the baseline, main and high profiles, without the layers of scalable and multiview
/// streams. With [`DecoderConfig::any_format`], this includes the profiles for 4:2:2, 4:4:4 and up to 14 bits per sample.
///
/// # Examples
///
/// ```
/// use xmf_h264::{access_units, DecodeError, Decoder, DecoderConfig};
///
/// /// `stream` is the content of a `.264` file.
/// fn decode_all(stream: &[u8]) -> Result<(), DecodeError> {
///     let mut decoder = Decoder::new(DecoderConfig::default());
///     for packet in access_units(stream) {
///         decoder.decode(packet)?;
///         while let Some(frame) = decoder.next_frame() {
///             let [y, _u, _v] = frame.planes();
///             for row in y.rows() {
///                 // Use the samples.
/// #               let _ = row;
///             }
///         }
///     }
///     // The last frames wait for others that could come before them.
///     decoder.flush();
///     while let Some(frame) = decoder.next_frame() {
///         // Use the frame.
/// #       let _ = frame;
///     }
///     Ok(())
/// }
/// # decode_all(&[]).unwrap();
/// ```
pub struct Decoder {
    stream: StreamDecoder,
}

impl Decoder {
    /// Creates a decoder. It allocates memory for frames only when it decodes.
    pub fn new(config: DecoderConfig) -> Self {
        Self {
            stream: StreamDecoder::new(config.max_frame_pixels, config.low_delay, config.any_format),
        }
    }

    /// Reads the configuration of an MP4 track: the content of its `avcC` box.
    ///
    /// The packets are then as in MP4 files, with a size before each NAL unit instead of a start code.
    ///
    /// # Errors
    ///
    /// Fails if the configuration is damaged or has parameters that this decoder does not support.
    pub fn configure(&mut self, avc_configuration: &[u8]) -> Result<()> {
        self.stream.configure(avc_configuration)
    }

    /// Decodes a packet: an access unit, which is all the NAL units of a picture.
    ///
    /// The NAL units have start codes (Annex B), unless [`configure`](Self::configure) was called. The end of a packet is
    /// always the end of a picture. A packet can also have a few pictures.
    ///
    /// Then call [`next_frame`](Self::next_frame) until it returns `None`. Frames that were not taken are dropped by the
    /// next call.
    ///
    /// # Errors
    ///
    /// The picture is dropped, and the next ones fail with [`DecodeError::KeyFrameRequired`] until an IDR picture or a
    /// recovery point, from which the picture becomes right after some frames. Only the right frames are given. The
    /// frames before it are all ready then: [`next_frame`](Self::next_frame) returns them.
    pub fn decode(&mut self, packet: &[u8]) -> Result<()> {
        self.stream.forget_ready();
        if packet.is_empty() {
            return Err(DecodeError::EmptyPacket);
        }
        self.stream.decode(packet)
    }

    /// Returns the next frame that is ready, in output order.
    ///
    /// If the stream can have B slices, a frame is only ready when no other one can come before it. So
    /// [`decode`](Self::decode) can give no frame, or several. With [`DecoderConfig::low_delay`], each picture is ready
    /// at once.
    pub fn next_frame(&mut self) -> Option<Frame> {
        self.stream.next_picture().map(Frame::new)
    }

    /// Makes all the decoded frames ready, at the end of a stream.
    pub fn flush(&mut self) {
        self.stream.flush();
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new(DecoderConfig::default())
    }
}

impl fmt::Debug for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder").finish_non_exhaustive()
    }
}
