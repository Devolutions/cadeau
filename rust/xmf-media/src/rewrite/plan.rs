use core::ops::Range;

use super::input::{Input, InputPacket};
use super::{report, Group, Progress, Rewrite, RewriteError};
use crate::Error;

/// How much longer it takes to encode a picture than to copy it, roughly. It is only for the progress.
const ENCODING_WORK: u64 = 100;

/// Part of the progress for reading the recording the first time.
const READING_PART: f64 = 0.05;

/// What becomes of the groups of a recording.
#[derive(Debug)]
pub(crate) struct Plan {
    /// In the order of the file. There is at least one.
    pub(crate) groups: Vec<PlannedGroup>,
    pub(crate) end_ns: u64,
    /// The work for the progress.
    total_work: u64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PlannedGroup {
    pub(super) group: Group,
    /// Time of the key frame. In a damaged file, it may not be the earliest one.
    pub(super) key_frame_ns: u64,
    pub(crate) is_encoded: bool,
    /// Whether a frame that is not shown can have something of the next groups.
    may_show_next: bool,
    /// Width and height, if the key frame tells them.
    size: Option<(u32, u32)>,
}

/// Part of a recording that is encoded alone, with its own encoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PlannedPart {
    pub(super) groups: Range<usize>,
    /// Whether a group before it has another size than the first one.
    pub(super) follows_other_size: bool,
}

impl PlannedGroup {
    /// Returns the work for one packet.
    pub(crate) fn packet_work(&self) -> u64 {
        if self.is_encoded {
            ENCODING_WORK
        } else {
            1
        }
    }
}

impl Plan {
    /// Returns the progress after the first reading.
    pub(crate) fn progress(&self, done_work: u64) -> Progress {
        #[allow(clippy::cast_precision_loss)] // It is only a display.
        let part = done_work as f64 / self.total_work.max(1) as f64;
        Progress::new(READING_PART + part * (1.0 - READING_PART))
    }

    /// Returns the group whose key frame has this time, which must be the one with this index.
    pub(super) fn next_group(&self, index: usize, key_frame_ns: u64) -> Result<PlannedGroup, RewriteError> {
        let group = self.groups.get(index).copied();
        group
            .filter(|group| group.key_frame_ns == key_frame_ns)
            .ok_or(RewriteError::InputChanged)
    }

    /// Returns the number of pixels of the largest picture, from the size that the file tells and those of the key frames.
    pub(super) fn largest_picture(&self, file_size: (u32, u32)) -> u64 {
        let sizes = self.groups.iter().filter_map(|planned| planned.size);
        let pixels = |(width, height)| u64::from(width) * u64::from(height);
        sizes.map(pixels).fold(pixels(file_size), u64::max)
    }

    /// Shares the groups between parts. This only depends on the recording, so that the copy is always the same.
    pub(super) fn parts(&self) -> Vec<PlannedPart> {
        /// Shortest time of a part, except the last one. A new encoder costs some size and quality.
        const MIN_PART_NS: u64 = 60 * 1_000_000_000;

        let first_size = self.groups.first().and_then(|planned| planned.size);
        let mut has_other_size = false;
        let mut part_ns = 0;
        let mut parts: Vec<PlannedPart> = Vec::new();
        for (index, planned) in self.groups.iter().enumerate() {
            let start_ns = planned.key_frame_ns;
            match parts.last_mut() {
                Some(part) if start_ns.saturating_sub(part_ns) < MIN_PART_NS => part.groups.end = index + 1,
                _ => {
                    part_ns = start_ns;
                    parts.push(PlannedPart {
                        groups: Range {
                            start: index,
                            end: index + 1,
                        },
                        follows_other_size: has_other_size,
                    });
                }
            }
            has_other_size |= planned.size != first_size;
        }
        parts
    }

    /// Reads the recording to find its groups.
    pub(crate) fn new(input: &mut Input, rewrite: &mut impl Rewrite) -> Result<Self, RewriteError> {
        let mut groups: Vec<PlannedGroup> = Vec::new();
        let duration_ns = input.duration_ns().unwrap_or(0);
        let mut end_ns = duration_ns;
        let mut last_done = 0;
        report(rewrite, Progress::new(0.0))?;
        let tracks = input.tracks();
        let input_codec = input.codec();
        input.read(|packet| {
            let packet = match packet {
                InputPacket::Video(packet) => packet,
                InputPacket::Other(packet) => {
                    let track = tracks.get(&packet.frame.track);
                    if !track.is_some_and(xmf_webm::Track::is_text) {
                        end_ns = end_ns.max(packet.frame.timestamp_ns);
                    }
                    return Ok(());
                }
                InputPacket::Damage { .. } | InputPacket::OtherDamage => return Ok(()),
            };
            let time_ns = packet.time_ns;
            end_ns = end_ns.max(time_ns);
            if packet.is_key_frame {
                if let Some(last) = groups.last_mut() {
                    last.group.end_ns = last.group.end_ns.max(time_ns);
                }
                groups.push(PlannedGroup {
                    group: Group {
                        start_ns: time_ns,
                        end_ns: time_ns,
                        packets: 0,
                        bytes: 0,
                    },
                    key_frame_ns: time_ns,
                    is_encoded: false,
                    may_show_next: false,
                    size: input_codec.key_frame_size(packet.data),
                });
            }
            if let Some(PlannedGroup {
                group, may_show_next, ..
            }) = groups.last_mut()
            {
                *may_show_next |= input_codec.may_hide_frame(packet.data);
                group.start_ns = group.start_ns.min(time_ns);
                group.end_ns = group.end_ns.max(time_ns);
                group.packets += 1;
                group.bytes += packet.data.len() as u64;
            }
            #[allow(clippy::cast_precision_loss)] // It is only for the progress.
            let part = time_ns as f64 / duration_ns.max(time_ns).max(1) as f64;
            // Without a duration, the end is not known.
            let mut progress = Progress::new(if duration_ns == 0 { 0.0 } else { part * READING_PART });
            // The times can go back in a damaged file.
            last_done = progress.done.max(last_done);
            progress.done = last_done;
            report(rewrite, progress)
        })?;
        groups.last_mut().ok_or(Error::NoVideo)?.group.end_ns = end_ns;

        input.check_tracks(rewrite)?;
        for planned in &mut groups {
            planned.is_encoded = rewrite.needs_encoding(&planned.group);
        }
        encode_what_shows_next(&mut groups);
        if groups.iter().any(|planned| planned.is_encoded) {
            input.check_can_encode(rewrite)?;
        }
        let total_work = groups
            .iter()
            .map(|planned| planned.group.packets * planned.packet_work())
            .sum();
        Ok(Self {
            groups,
            end_ns,
            total_work,
        })
    }
}

/// Also encodes the groups whose copy could still have what the new pictures of a later group do not.
fn encode_what_shows_next(groups: &mut [PlannedGroup]) {
    /// How many pictures an encoder can look ahead. libaom has 48 at most, and SVT-AV1 about 120.
    const MAX_LOOKAHEAD: u64 = 250;

    // Pictures from the end of the group to the next one that `Rewrite` chose, or `None` if there is no such one.
    let mut distance = None;
    for planned in groups.iter_mut().rev() {
        if planned.is_encoded {
            distance = Some(0);
            continue;
        }
        planned.is_encoded = planned.may_show_next && distance.is_some_and(|distance| distance < MAX_LOOKAHEAD);
        distance = distance.map(|distance: u64| distance.saturating_add(planned.group.packets));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the groups that are encoded, when only the last one is chosen.
    fn encoded(groups: &[(u64, bool)]) -> Vec<bool> {
        let mut groups: Vec<_> = groups
            .iter()
            .map(|&(packets, may_show_next)| PlannedGroup {
                group: Group {
                    start_ns: 0,
                    end_ns: 0,
                    packets,
                    bytes: 0,
                },
                key_frame_ns: 0,
                is_encoded: false,
                may_show_next,
                size: None,
            })
            .collect();
        encode_what_shows_next(&mut groups);
        assert!(groups.iter().all(|planned| !planned.is_encoded));
        if let Some(last) = groups.last_mut() {
            last.is_encoded = true;
        }
        encode_what_shows_next(&mut groups);
        groups.iter().map(|planned| planned.is_encoded).collect()
    }

    #[test]
    fn frames_that_are_not_shown_are_not_copied_before() {
        assert_eq!(
            encoded(&[(100, false), (100, false), (100, false)]),
            [false, false, true]
        );
        assert_eq!(encoded(&[(100, true), (100, true), (100, true)]), [true, true, true]);
        // The encoder can look further than the next group.
        assert_eq!(encoded(&[(100, true), (10, false), (100, true)]), [true, false, true]);
        assert_eq!(encoded(&[(100, true), (250, true), (100, true)]), [false, true, true]);
        assert_eq!(
            encoded(&[(100, true), (150, false), (100, true), (1, false)]),
            [false, false, true, true]
        );
    }
}
