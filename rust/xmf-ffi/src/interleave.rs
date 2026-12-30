//! Puts the pictures and the sound of a recording in order.

use std::collections::VecDeque;

use xmf_webm::Dimensions;

use crate::audio::SoundEncoder;
use crate::writer::{EncodedFrame, RecordingWriter};

/// An encoded picture that waits for the sound before it.
struct Picture {
    data: Vec<u8>,
    size: Dimensions,
    timestamp_ns: u64,
    end_ns: u64,
    is_key_frame: bool,
}

/// Writes the packets of both tracks in the order of their times, as files need them.
///
/// A picture is always first in the file, because the header depends on it.
#[derive(Default)]
pub(crate) struct Interleaver {
    /// The pictures that are not written yet. The sound encoder keeps its own packets.
    pictures: VecDeque<Picture>,
    has_started: bool,
    /// Time of the last packet of sound that was written.
    last_sound_ns: u64,
}

impl Interleaver {
    pub(crate) fn push_picture(&mut self, frame: &EncodedFrame<'_>) {
        self.pictures.push_back(Picture {
            data: frame.data.to_vec(),
            size: frame.size,
            timestamp_ns: frame.timestamp_ns,
            end_ns: frame.end_ns,
            is_key_frame: frame.is_key_frame,
        });
    }

    /// Returns the time of the last sound that was written. The next picture cannot be before.
    pub(crate) fn last_sound_ns(&self) -> u64 {
        self.last_sound_ns
    }

    /// Writes what nothing can precede anymore, if the next picture is not before `next_picture_ns`.
    ///
    /// The C interface has no way to report that the output failed, and the next writes will fail too.
    pub(crate) fn write(&mut self, sound: &mut SoundEncoder, writer: &mut RecordingWriter, next_picture_ns: u64) {
        loop {
            let next_sound_ns = sound.next_timestamp_ns();
            match self.pictures.front() {
                Some(picture) if picture.timestamp_ns <= next_sound_ns => self.write_picture(writer),
                None if !self.has_started || next_sound_ns > next_picture_ns => return,
                _ => {
                    // Without a packet, the sound before the picture is still to come.
                    let Some(packet) = sound.pop_packet() else {
                        return;
                    };
                    let _ = writer.write_sound(&packet);
                    self.last_sound_ns = packet.timestamp_ns;
                }
            }
        }
    }

    /// Writes all the rest.
    pub(crate) fn finish(&mut self, sound: &mut SoundEncoder, writer: &mut RecordingWriter) {
        self.write(sound, writer, u64::MAX);
        while !self.pictures.is_empty() {
            self.write_picture(writer);
        }
    }

    fn write_picture(&mut self, writer: &mut RecordingWriter) {
        if let Some(picture) = self.pictures.pop_front() {
            self.has_started = true;
            let _ = writer.write(&EncodedFrame {
                data: &picture.data,
                size: picture.size,
                timestamp_ns: picture.timestamp_ns,
                end_ns: picture.end_ns,
                is_key_frame: picture.is_key_frame,
            });
        }
    }
}
