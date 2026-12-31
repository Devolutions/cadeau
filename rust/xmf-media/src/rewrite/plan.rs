use super::input::{Input, InputPacket};
use super::{report, Group, Progress, Rewrite, RewriteError};
use crate::Error;

/// How much longer it takes to encode a picture than to copy it, roughly. It is only for the progress.
const ENCODING_WORK: u64 = 100;

/// Part of the progress for reading the recording the first time.
pub(super) const READING_PART: f64 = 0.05;

/// What becomes of the groups of a recording.
#[derive(Debug)]
pub(super) struct Plan {
    /// In the order of the file. There is at least one.
    pub(super) groups: Vec<PlannedGroup>,
    pub(super) end_ns: u64,
    /// The work for the progress.
    pub(super) total_work: u64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct PlannedGroup {
    pub(super) group: Group,
    /// Time of the key frame. In a damaged file, it may not be the earliest one.
    pub(super) key_frame_ns: u64,
    pub(super) is_encoded: bool,
}

impl PlannedGroup {
    /// Returns the work for one packet.
    pub(super) fn packet_work(&self) -> u64 {
        if self.is_encoded {
            ENCODING_WORK
        } else {
            1
        }
    }
}

impl Plan {
    /// Reads the recording to find its groups.
    pub(super) fn new(input: &mut Input, rewrite: &mut impl Rewrite) -> Result<Self, RewriteError> {
        let mut groups: Vec<PlannedGroup> = Vec::new();
        let duration_ns = input.duration_ns().unwrap_or(0);
        let mut end_ns = duration_ns;
        let mut last_done = 0;
        report(rewrite, Progress::new(0.0))?;
        let tracks = input.tracks();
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
                InputPacket::Damage { .. } => return Ok(()),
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
                });
            }
            if let Some(PlannedGroup { group, .. }) = groups.last_mut() {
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

        for planned in &mut groups {
            planned.is_encoded = rewrite.needs_encoding(&planned.group);
        }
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
