use std::collections::{BTreeMap, BTreeSet};

use xmf_webm::{CodecId, FrameCipher, Packet, Track, TrackNumber};

use crate::rewrite::{Input, InputPacket};
use crate::{ActivityDetector, ChangeDetector, Error, FileSource, RewriteError, Silence};

/// Part of a recording. The times are in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct StillPart {
    /// Where it starts.
    pub start_ns: u64,
    /// Where it ends, which is when something happens again.
    pub end_ns: u64,
}

impl StillPart {
    fn duration_ns(self) -> u64 {
        self.end_ns.saturating_sub(self.start_ns)
    }
}

/// What [`StillFinder`] finds.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct StillParts {
    /// Parts where nothing happens, in order.
    pub still: Vec<StillPart>,
    /// Parts that are damaged, or that cannot be decoded, in order. None of them is in a still part.
    pub unknown: Vec<StillPart>,
}

/// Finds the parts of a WebM or MP4 file where nothing happens, so that a player can skip them.
///
/// In such a part, the picture does not change, no sound can be heard, and no text starts or ends, which includes the events of a
/// recording. What cannot be decoded is never in one. After damage, this is the case of all the pictures until a key frame.
///
/// To make a shorter copy instead, use [`ActivityDetector`].
#[derive(Debug, Clone, Copy)]
pub struct StillFinder {
    silence: Silence,
    min_ns: u64,
}

impl Default for StillFinder {
    fn default() -> Self {
        Self {
            silence: Silence::default(),
            min_ns: Self::DEFAULT_MIN_NS,
        }
    }
}

impl StillFinder {
    /// Parts that are shorter are not given by default.
    pub const DEFAULT_MIN_NS: u64 = 2_000_000_000;

    /// Creates it with the default settings.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Changes which sound counts as silence.
    #[must_use]
    pub fn with_silence(mut self, silence: Silence) -> Self {
        self.silence = silence;
        self
    }

    /// Changes the duration of the shortest part. A part always has a duration, so 0 is the same as 1.
    #[must_use]
    pub fn with_min_ns(mut self, min_ns: u64) -> Self {
        self.min_ns = min_ns.max(1);
        self
    }

    /// Looks for the still parts of a file. This decodes the pictures around those that can be in one.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read, when it has no video, when the codec of the video is not supported, and when a track is
    /// encrypted. Damaged parts are not an error.
    pub fn find(&self, source: impl Into<FileSource>) -> Result<StillParts, RewriteError> {
        self.find_in(&mut Input::open(&source.into())?)
    }

    /// Does the same as [`find`](Self::find) for a file that is encrypted, with its key. The key is not used if the file is not
    /// encrypted.
    ///
    /// # Errors
    ///
    /// Fails in the other cases of [`find`](Self::find), and when the key is wrong.
    pub fn find_with_cipher(
        &self,
        source: impl Into<FileSource>,
        cipher: impl FrameCipher + Send + Sync + 'static,
    ) -> Result<StillParts, RewriteError> {
        let mut input = Input::open(&source.into())?;
        input.add_cipher(cipher);
        self.find_in(&mut input)
    }

    fn find_in(self, input: &mut Input) -> Result<StillParts, RewriteError> {
        let survey = Survey::new(input, self.silence)?;
        let Survey {
            mut active,
            mut unknown,
            end_ns,
            ..
        } = survey;
        active.extend(&unknown);
        let quiet = self.gaps(&mut active, end_ns);

        // The pictures of a group need those before them, back to its key frame.
        let ends = survey.key_frames.iter().skip(1).copied().chain([u64::MAX]);
        let groups = survey.key_frames.iter().copied().zip(ends);
        let is_needed: Vec<bool> = groups
            .map(|(start_ns, end_ns)| {
                let next = quiet.partition_point(|part| part.end_ns <= start_ns);
                quiet.get(next).is_some_and(|part| part.start_ns < end_ns)
            })
            .collect();
        if is_needed.contains(&true) {
            let pictures = Pictures::new(input, &is_needed, end_ns)?;
            active.extend(pictures.changed);
            active.extend(&pictures.unknown);
            unknown.extend(pictures.unknown);
        }
        Ok(StillParts {
            still: self.gaps(&mut active, end_ns),
            unknown: merge(unknown),
        })
    }

    /// Returns the times until `end_ns` between those that are active.
    fn gaps(&self, active: &mut [StillPart], end_ns: u64) -> Vec<StillPart> {
        active.sort_unstable_by_key(|part| part.start_ns);
        let mut gaps = Vec::new();
        let mut start_ns = 0;
        for part in active.iter().copied().chain([point(end_ns)]) {
            let gap = StillPart {
                start_ns,
                end_ns: part.start_ns.min(end_ns),
            };
            if gap.duration_ns() >= self.min_ns {
                gaps.push(gap);
            }
            start_ns = start_ns.max(part.end_ns);
        }
        gaps
    }
}

fn point(time_ns: u64) -> StillPart {
    StillPart {
        start_ns: time_ns,
        end_ns: time_ns,
    }
}

/// Puts together the parts that touch each other.
fn merge(mut parts: Vec<StillPart>) -> Vec<StillPart> {
    parts.sort_unstable_by_key(|part| part.start_ns);
    let mut merged: Vec<StillPart> = Vec::new();
    for part in parts {
        match merged.last_mut() {
            Some(last) if part.start_ns <= last.end_ns => last.end_ns = last.end_ns.max(part.end_ns),
            _ => merged.push(part),
        }
    }
    merged
}

/// What is known without decoding the pictures.
#[derive(Debug, Default)]
struct Survey {
    /// When something can be heard, starts or ends.
    active: Vec<StillPart>,
    /// What cannot be read, until the next key frame.
    unknown: Vec<StillPart>,
    /// Times of the key frames, in the order of the file.
    key_frames: Vec<u64>,
    /// Time of the last packet. What comes after it may be lost, even if the file tells a longer duration.
    end_ns: u64,
}

impl Survey {
    fn new(input: &mut Input, silence: Silence) -> Result<Self, RewriteError> {
        let tracks = input.tracks();
        let mut survey = Self::default();
        let mut detector = ActivityDetector::new(silence);
        let mut last_picture_ns = 0;
        let mut last_sounds: BTreeMap<TrackNumber, u64> = BTreeMap::new();
        let mut lost_since = None;
        input.read(|packet| {
            match packet {
                InputPacket::Video(packet) => {
                    last_picture_ns = packet.time_ns;
                    survey.end_ns = survey.end_ns.max(packet.time_ns);
                    if packet.is_key_frame {
                        if survey.key_frames.is_empty() {
                            // There is no picture before.
                            survey.push_active(StillPart {
                                start_ns: 0,
                                end_ns: packet.time_ns,
                            });
                        }
                        survey.key_frames.push(packet.time_ns);
                        survey.end_loss(&mut lost_since, packet.time_ns);
                    } else if survey.key_frames.is_empty() {
                        lost_since.get_or_insert(0);
                    }
                }
                InputPacket::Other(packet) => {
                    let Some(track) = tracks.get(&packet.frame.track).filter(|track| !track.is_signatures()) else {
                        return Ok(());
                    };
                    if !track.is_text() && !track.is_video() {
                        last_sounds.insert(packet.frame.track, packet.frame.timestamp_ns);
                    }
                    survey.take_other(track, &packet, &mut detector);
                }
                InputPacket::Damage { .. } | InputPacket::OtherDamage => {
                    // The packets that are lost can be from just after the last one of any of these tracks.
                    let last_ns = last_sounds.values().copied().fold(last_picture_ns, u64::min);
                    let since_ns = lost_since.get_or_insert(last_ns);
                    *since_ns = last_ns.min(*since_ns);
                }
            }
            Ok(())
        })?;
        let end_ns = survey.end_ns;
        survey.end_loss(&mut lost_since, end_ns);
        if survey.key_frames.is_empty() {
            survey.push_active(StillPart { start_ns: 0, end_ns });
        }
        Ok(survey)
    }

    /// Takes a packet that is not of the first video.
    fn take_other(&mut self, track: &Track, packet: &Packet<'_>, detector: &mut ActivityDetector) {
        let time_ns = packet.frame.timestamp_ns;
        self.end_ns = self.end_ns.max(time_ns);
        if track.is_text() {
            let end_ns = time_ns.saturating_add(packet.duration_ns.unwrap_or(0));
            self.active.extend([point(time_ns), point(end_ns)]);
            return;
        }
        if track.is_video() {
            // Another video is not decoded.
            self.active.push(point(time_ns));
            return;
        }
        if detector.is_active(track, packet) {
            let duration_ns = match track.codec_id {
                CodecId::Opus => packet.duration_ns.unwrap_or(MAX_OPUS_NS),
                _ => packet.duration_ns.unwrap_or(0),
            };
            self.push_active(StillPart {
                start_ns: time_ns.saturating_sub(track.codec_delay_ns),
                end_ns: time_ns.saturating_add(duration_ns),
            });
        }
    }

    /// Adds a part, or makes the last one longer: a long recording has millions of packets of sound.
    fn push_active(&mut self, part: StillPart) {
        match self.active.last_mut() {
            Some(last) if (last.start_ns..=last.end_ns).contains(&part.start_ns) => {
                last.end_ns = last.end_ns.max(part.end_ns);
            }
            _ => self.active.push(part),
        }
    }

    fn end_loss(&mut self, lost_since: &mut Option<u64>, end_ns: u64) {
        if let Some(start_ns) = lost_since.take() {
            self.unknown.push(StillPart {
                start_ns: start_ns.min(end_ns),
                end_ns,
            });
        }
    }
}

/// Longest packet of Opus, for those whose duration is not in the file.
const MAX_OPUS_NS: u64 = 120_000_000;

/// What decoding the pictures tells.
#[derive(Debug, Default)]
struct Pictures {
    changed: Vec<StillPart>,
    unknown: Vec<StillPart>,
}

impl Pictures {
    /// Decodes the groups of pictures that `is_needed` tells, which has one item for each key frame.
    fn new(input: &mut Input, is_needed: &[bool], end_ns: u64) -> Result<Self, RewriteError> {
        let mut pictures = Self::default();
        let mut detector = ChangeDetector::new(input.codec());
        let mut key_frames = 0usize;
        // The survey has the parts that the file lost. These are those that cannot be decoded.
        let mut lost_since = None;
        let mut needs_key_frame = true;
        // Pictures that the decoder did not give yet.
        let mut waiting = BTreeSet::new();
        input.read(|packet| {
            let packet = match packet {
                InputPacket::Video(packet) => packet,
                InputPacket::Damage { .. } => {
                    needs_key_frame = true;
                    return Ok(());
                }
                InputPacket::Other(_) | InputPacket::OtherDamage => return Ok(()),
            };
            let time_ns = packet.time_ns;
            if packet.is_key_frame {
                key_frames += 1;
                needs_key_frame = false;
                if let Some(start_ns) = lost_since.take() {
                    pictures.unknown.push(StillPart {
                        start_ns,
                        end_ns: time_ns.max(start_ns),
                    });
                }
            }
            let index = key_frames.checked_sub(1);
            if needs_key_frame || !index.is_some_and(|index| is_needed.get(index) == Some(&true)) {
                return Ok(());
            }
            let mut take = |waiting: &mut BTreeSet<u64>, time_ns, is_changed| {
                waiting.remove(&time_ns);
                if is_changed {
                    pictures.changed.push(point(time_ns));
                }
            };
            if packet.is_key_frame {
                // As for a player that starts here.
                detector
                    .restart(|time_ns, is_changed| take(&mut waiting, time_ns, is_changed))
                    .map_err(Error::Decode)?;
            }
            waiting.insert(time_ns);
            // The detector does not know the data next to a packet, such as the transparency.
            let is_right = packet.additions.is_empty()
                && detector
                    .check(packet.data, time_ns, |time_ns, is_changed| {
                        take(&mut waiting, time_ns, is_changed);
                    })
                    .is_ok();
            if !is_right {
                needs_key_frame = true;
                // Pictures of earlier packets can be lost too.
                lost_since = Some(waiting.pop_first().unwrap_or(time_ns));
                waiting.clear();
            }
            Ok(())
        })?;
        if let Some(start_ns) = lost_since {
            pictures.unknown.push(StillPart {
                start_ns,
                end_ns: end_ns.max(start_ns),
            });
        }
        // The decoder never showed them, so nobody knows what they have.
        pictures.changed.extend(waiting.into_iter().map(point));
        Ok(pictures)
    }
}
