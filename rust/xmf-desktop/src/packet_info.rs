//! What a packet says about its picture.

use crate::size::coded_size;
use crate::units::{first_picture, unit_type, units, SEQUENCE_PARAMETER_SET};

/// What a decoder such as WebCodecs must know about an H.264 packet with start codes.
///
/// # Examples
///
/// ```
/// use xmf_desktop::{Encoder, EncoderConfig, PacketInfo, Source};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut encoder = Encoder::new(EncoderConfig::new(64, 48))?;
/// let pixels = vec![90; 64 * 48 * 4];
/// encoder.encode(Source { data: &pixels, stride: 64 * 4, width: 64, height: 48 }, 0, &Default::default())?;
/// let packet = encoder.next_packet().ok_or("the first image has a packet")?;
/// let info = PacketInfo::new(packet.data);
/// assert!(info.has_picture && info.is_key_frame);
/// assert_eq!(info.coded_size, Some((64, 48)));
/// assert!(info.codec.is_some_and(|codec| codec.starts_with("avc1.")));
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct PacketInfo {
    /// Whether the packet has a picture. A decoder gives none for a packet that is empty or that only has parameters.
    pub has_picture: bool,
    /// Whether a new decoder can start with it.
    pub is_key_frame: bool,
    /// The name of the format for WebCodecs, such as `avc1.64002a`, if the packet has parameters. Key frames do.
    pub codec: Option<String>,
    /// The width and height of the pictures without the cropping, if the packet has parameters. They stay until the next ones.
    ///
    /// A [`Joiner`](crate::Joiner) needs pictures of this size. Do not give it to the `VideoDecoder` of a browser as
    /// `codedWidth` and `codedHeight`: some then hide rows that the joiner needs. And the `codedHeight` of a `VideoFrame` can be
    /// larger than this one.
    pub coded_size: Option<(usize, usize)>,
}

impl PacketInfo {
    /// Reads a packet. Damaged ones have less information.
    pub fn new(packet: &[u8]) -> Self {
        let picture = first_picture(packet);
        let parameters = units(packet).find(|unit| unit_type(unit) == Some(SEQUENCE_PARAMETER_SET));
        let codec = parameters.and_then(|unit| match *unit {
            [_, profile, constraints, level, ..] => Some(format!("avc1.{profile:02x}{constraints:02x}{level:02x}")),
            _ => None,
        });
        Self {
            has_picture: picture.is_some(),
            is_key_frame: picture == Some(true),
            codec,
            coded_size: parameters.and_then(coded_size),
        }
    }
}
