use core::ops::Range;

#[cfg(feature = "opus")]
use xmf_opus::{packet_len, StreamHeader};
use xmf_webm::{CodecId, Track, TrackSettings};

use super::area::{is_during, MAX_TIME_ERROR_NS};
#[cfg(not(feature = "opus"))]
use crate::absent::{packet_len, StreamHeader};

/// Shortest time that is also silent on both sides, in nanoseconds: a packet of 20 ms.
///
/// The decoder mixes the end of a packet with the next one, so a packet next to the time also has a part of it.
const MIN_MARGIN_NS: u64 = 20_000_000;

/// Samples of the shortest frame, at 48 kHz: 2.5 ms.
const SHORTEST_FRAME: usize = 120;

/// Most frames in a packet: 120 ms.
const MAX_FRAMES: usize = 48;

/// Frame that is silent in each size of the mode for music.
const SILENT_FRAME: [u8; 2] = [0xff, 0xfe];

/// Tells whether the sound of a track can be replaced by silence.
pub(super) fn can_be_silent(track: &Track) -> bool {
    // Opus with more channels has several streams in a packet, and `StreamHeader` does not read it.
    let is_known = |private: &Vec<u8>| StreamHeader::parse(private).is_some();
    cfg!(feature = "opus") && track.codec_id == CodecId::Opus && track.codec_private.as_ref().map_or(true, is_known)
}

/// Where a packet comes from. The check of the copy must not find more than what was replaced, although the times can be a little
/// different there.
#[derive(Debug, Clone, Copy)]
pub(super) enum SoundFile {
    Recording,
    Copy,
}

pub(super) fn is_sound(track: &Track) -> bool {
    matches!(track.settings, TrackSettings::Audio(_))
}

/// Tells whether a packet has a part of the sound of one of these times.
///
/// `time_ns` is the time of the packet in the file. Files give the times before the delay of the codec is removed.
pub(super) fn is_silent(times: &[Range<u64>], file: SoundFile, track: &Track, time_ns: u64, packet: &[u8]) -> bool {
    let duration_ns = packet_len(packet).map_or(0, |len| len as u64 * 1_000_000_000 / 48_000);
    let margin_ns = duration_ns.max(MIN_MARGIN_NS)
        + match file {
            SoundFile::Recording => MAX_TIME_ERROR_NS,
            SoundFile::Copy => 0,
        };
    let start_ns = time_ns.saturating_sub(track.codec_delay_ns);
    let heard = start_ns.saturating_sub(margin_ns)..start_ns.saturating_add(duration_ns + margin_ns);
    times.iter().any(|time| is_during(&heard, time))
}

/// Silent packet with the duration of another one.
#[derive(Debug, Clone, Default)]
pub(super) struct SilentPacket {
    data: Vec<u8>,
}

impl SilentPacket {
    /// Returns the silent packet, or `None` if the duration of the other one is not known: it cannot be played either.
    pub(super) fn like(&mut self, packet: &[u8]) -> Option<&[u8]> {
        let len = packet_len(packet).ok()?;
        // The first byte tells the mode and the size of the frames, the channels, and the number of frames. The sizes of the mode for
        // music in the full band are 2.5, 5, 10 and 20 ms.
        let (size, frames) = (0u8..4).rev().find_map(|size| {
            let frame_len = SHORTEST_FRAME << size;
            let is_right = len % frame_len == 0 && (1..=MAX_FRAMES).contains(&(len / frame_len));
            is_right.then_some((size, len / frame_len))
        })?;
        let is_stereo = packet.first()? & 4;
        let start = (28 + size) << 3 | is_stereo;
        self.data.clear();
        if frames == 1 {
            self.data.push(start);
        } else {
            // Any number of frames, which have the same size.
            self.data.extend([start | 3, u8::try_from(frames).ok()?]);
        }
        (0..frames).for_each(|_| self.data.extend(SILENT_FRAME));
        Some(&self.data)
    }
}

#[cfg(all(test, feature = "opus"))]
#[allow(clippy::unwrap_used)] // A panic is how a test fails.
mod tests {
    use xmf_opus::{Channels, Decoder, SampleRate};

    use super::*;

    #[test]
    fn silent_packets_have_the_same_duration() {
        let mut silent = SilentPacket::default();
        for config in 0..32u8 {
            for frames in 1..=MAX_FRAMES {
                for stereo in [0, 4] {
                    let packet = [config << 3 | stereo | 3, u8::try_from(frames).unwrap()];
                    let Ok(len) = packet_len(&packet) else {
                        // More than 120 ms.
                        continue;
                    };
                    let silence = silent.like(&packet).unwrap();
                    assert_eq!(packet_len(silence), Ok(len), "{packet:?}");
                    assert_eq!(silence[0] & 4, stereo);
                    let mut decoder = Decoder::new(SampleRate::Hz48000, Channels::Stereo);
                    let mut sound = vec![1.0f32; len * 2];
                    decoder.decode(silence, &mut sound).unwrap();
                    assert!(sound.iter().all(|sample| sample.abs() < 1e-6), "{packet:?}");
                }
            }
        }
        // The one that encoders make.
        assert_eq!(silent.like(&[0xf8, 1, 2, 3]).unwrap(), [0xf8, 0xff, 0xfe]);
        assert!(silent.like(&[]).is_none());
    }
}
