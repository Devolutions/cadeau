//! Puts the pictures, the sound and the events of a recording in order.

use std::collections::VecDeque;
use std::io::{Seek, Write};

use xmf_webm::Dimensions;

use crate::audio::SoundEncoder;
use crate::events::Event;
use crate::writer::{EncodedFrame, RecordingWriter};

/// Highest size of the events in memory, in bytes.
const MAX_EVENT_BYTES: usize = 1024 * 1024;

/// An encoded picture that waits for what is before it.
struct Picture {
    data: Vec<u8>,
    size: Dimensions,
    timestamp_ns: u64,
    end_ns: u64,
    is_key_frame: bool,
}

/// Writes the packets of all the tracks in the order of their times, as files need them.
///
/// A picture is always first in the file, because the header depends on it.
#[derive(Default)]
pub(crate) struct Interleaver {
    /// The pictures that are not written yet. The sound encoder keeps its own packets.
    pictures: VecDeque<Picture>,
    /// The events that are not written yet, with their times in nanoseconds. They are in order.
    events: VecDeque<(u64, Event)>,
    /// Size of these events.
    event_bytes: usize,
    /// Size of the events that were written after the last picture. The muxer keeps them until the next one.
    held_event_bytes: usize,
    has_started: bool,
    /// Time of the last packet that was written, of any track.
    last_ns: u64,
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

    /// Whether there is enough memory for one more event.
    pub(crate) fn has_room_for(&self, event: &Event) -> bool {
        self.event_bytes + self.held_event_bytes + event.memory_size() <= MAX_EVENT_BYTES
    }

    /// Adds an event. If it is too late for its time, it gets the time of the last packet.
    pub(crate) fn push_event(&mut self, time_ns: u64, event: Event) {
        self.event_bytes += event.memory_size();
        let index = self.events.partition_point(|(other, _)| *other <= time_ns);
        self.events.insert(index, (time_ns, event));
    }

    /// Whether some events are not written yet.
    pub(crate) fn has_events(&self) -> bool {
        !self.events.is_empty()
    }

    /// Returns the time of the last packet that was written. The next picture cannot be before.
    pub(crate) fn last_ns(&self) -> u64 {
        self.last_ns
    }

    /// Writes what nothing can precede anymore, if the next picture is not before `next_picture_ns`.
    ///
    /// The writer keeps the error if the output fails, and the next writes will fail too.
    pub(crate) fn write<F: Write + Seek, S: Write>(
        &mut self,
        mut sound: Option<&mut SoundEncoder>,
        writer: &mut RecordingWriter<F, S>,
        next_picture_ns: u64,
    ) {
        loop {
            let picture_ns = self.pictures.front().map(|picture| picture.timestamp_ns);
            if !self.has_started {
                if picture_ns.is_none() {
                    return;
                }
                self.write_picture(writer);
                continue;
            }
            let next_sound_ns = sound.as_ref().map_or(u64::MAX, |sound| sound.next_timestamp_ns());
            let event_limit_ns = picture_ns.unwrap_or(next_picture_ns).min(next_sound_ns);
            if self.next_event_ns().is_some_and(|event| event <= event_limit_ns) {
                self.write_event(writer);
                continue;
            }
            match picture_ns {
                Some(picture) if picture <= next_sound_ns => self.write_picture(writer),
                None if next_sound_ns > next_picture_ns => return,
                _ => {
                    // Without a packet, the sound before the picture is still to come.
                    let Some(packet) = sound.as_mut().and_then(|sound| sound.pop_packet()) else {
                        return;
                    };
                    let _ = writer.write_sound(&packet);
                    self.last_ns = packet.timestamp_ns;
                }
            }
        }
    }

    /// Writes all the rest.
    pub(crate) fn finish<F: Write + Seek, S: Write>(
        &mut self,
        sound: Option<&mut SoundEncoder>,
        writer: &mut RecordingWriter<F, S>,
    ) {
        self.write(sound, writer, u64::MAX);
        self.write(None, writer, u64::MAX);
    }

    /// Returns the time that the next event has in the file.
    fn next_event_ns(&self) -> Option<u64> {
        self.events.front().map(|(time_ns, _)| self.last_ns.max(*time_ns))
    }

    fn write_event<F: Write + Seek, S: Write>(&mut self, writer: &mut RecordingWriter<F, S>) {
        let time_ns = self.next_event_ns().unwrap_or(self.last_ns);
        if let Some((_, event)) = self.events.pop_front() {
            self.event_bytes -= event.memory_size();
            self.held_event_bytes += event.memory_size();
            let _ = writer.write_event(time_ns, &event);
            self.last_ns = time_ns;
        }
    }

    fn write_picture<F: Write + Seek, S: Write>(&mut self, writer: &mut RecordingWriter<F, S>) {
        if let Some(picture) = self.pictures.pop_front() {
            self.has_started = true;
            self.last_ns = self.last_ns.max(picture.timestamp_ns);
            let _ = writer.write(&EncodedFrame {
                data: &picture.data,
                size: picture.size,
                timestamp_ns: picture.timestamp_ns,
                end_ns: picture.end_ns,
                is_key_frame: picture.is_key_frame,
            });
            if self.held_event_bytes > 0 {
                self.held_event_bytes = 0;
                // The events are in the file now, even if the program stops.
                let _ = writer.sync();
            }
        }
    }
}
