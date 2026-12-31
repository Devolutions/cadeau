use std::collections::BTreeMap;

use xmf_webm::{Packet, Track};

use crate::decoder::Decoder;
use crate::{DecodeError, VideoCodec};

/// Threads for reading a whole file.
pub(crate) fn checking_threads() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from).min(4)
}

/// Tells whether the pictures of a WebM file can be decoded, without using them.
///
/// It is for [`Recovery::check_pictures`](xmf_webm::Recovery::check_pictures) and
/// [`repair_file_and_check_pictures`](xmf_webm::repair_file_and_check_pictures).
#[derive(Debug, Default)]
pub struct PictureChecker {
    /// For each number of track.
    tracks: BTreeMap<u8, TrackChecker>,
}

#[derive(Debug)]
struct TrackChecker {
    /// Absent when it could not be created.
    decoder: Option<Decoder>,
    /// Whether a packet could be decoded, so that the format is known to be supported.
    is_supported: bool,
}

impl PictureChecker {
    /// Creates a checker for a file.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes the next packet of a track.
    ///
    /// A format that the decoder does not have is not an error of the file. But when the packets before have a format that it has, this
    /// error comes from damaged data.
    pub fn is_right(&mut self, track: &Track, packet: &Packet<'_>) -> bool {
        let Some(codec) = VideoCodec::from_webm(&track.codec_id) else {
            return true;
        };
        let checker = self.tracks.entry(packet.frame.track.get());
        let checker = checker.or_insert_with(|| TrackChecker::new(codec));
        checker.is_right(packet.frame.data)
    }
}

impl TrackChecker {
    fn new(codec: VideoCodec) -> Self {
        Self {
            decoder: Decoder::new(codec, checking_threads(), &[]).ok(),
            is_supported: false,
        }
    }

    fn is_right(&mut self, packet: &[u8]) -> bool {
        let Some(decoder) = &mut self.decoder else {
            return true;
        };
        let result = decoder.decode(packet, 0);
        while decoder.next_frame().is_some() {}
        match result {
            Ok(()) => {
                self.is_supported = true;
                true
            }
            Err(DecodeError::Damaged(_) | DecodeError::EmptyPacket) => false,
            // The last two are only for sound.
            Err(DecodeError::OutOfMemory | DecodeError::HeadersTooLarge | DecodeError::BufferTooSmall) => true,
            Err(DecodeError::Unsupported(_) | DecodeError::TooLarge { .. } | DecodeError::KeyFrameNeeded) => {
                !self.is_supported
            }
        }
    }
}
