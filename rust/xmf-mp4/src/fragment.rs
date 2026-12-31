//! Fragments: a few consecutive samples with their own index, which can be read as soon as they are written.

use crate::boxes::{kind, put_box, put_full_box, put_u32, put_u64, to_u32, BOX_HEADER_LEN};
use crate::movie::{TrackKind, DELTA_SAMPLE_FLAGS, KEY_SAMPLE_FLAGS};

/// Samples of a track that are not written yet.
#[derive(Debug, Default)]
pub(crate) struct TrackFragment {
    /// Time of the first sample, in units of the time scale of the track.
    pub(crate) start: u64,
    pub(crate) starts_with_keyframe: bool,
    pub(crate) samples: Vec<FragmentSample>,
    pub(crate) data: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FragmentSample {
    pub(crate) len: u32,
    pub(crate) duration: u32,
}

/// The samples of a track in a fragment.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Part<'a> {
    pub(crate) track_id: u32,
    pub(crate) kind: TrackKind,
    pub(crate) samples: &'a TrackFragment,
}

impl TrackFragment {
    pub(crate) fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Adds a sample. The first one gives the start.
    pub(crate) fn push(&mut self, time: u64, duration: u32, is_keyframe: bool, data: &[u8]) {
        if self.is_empty() {
            self.start = time;
            self.starts_with_keyframe = is_keyframe;
        }
        self.data.extend_from_slice(data);
        self.samples.push(FragmentSample {
            len: to_u32(data.len()),
            duration,
        });
    }

    /// Removes the last sample, which starts at `time`, and returns it as a fragment.
    pub(crate) fn split_last(&mut self, time: u64) -> Self {
        let Some(sample) = self.samples.pop() else {
            return Self::default();
        };
        let len = usize::try_from(sample.len).unwrap_or(usize::MAX);
        Self {
            start: time,
            starts_with_keyframe: self.starts_with_keyframe && self.is_empty(),
            samples: vec![sample],
            data: self.data.split_off(self.data.len().saturating_sub(len)),
        }
    }

    /// Forgets the samples, and the memory above `max_capacity`.
    pub(crate) fn clear(&mut self, max_capacity: usize) {
        self.samples.clear();
        self.data.clear();
        self.data.shrink_to(max_capacity);
    }
}

/// Encodes everything that goes before the data of the parts: a `moof`, and the start of an `mdat`.
///
/// Each part has some samples. The data must be below 4 GiB in total.
pub(crate) fn encode_header(sequence_number: u32, parts: &[Part<'_>]) -> Vec<u8> {
    let sample_count: usize = parts.iter().map(|part| part.samples.samples.len()).sum();
    let mut data_offset_positions = Vec::new();
    let mut bytes = Vec::with_capacity(128 * parts.len() + 8 * sample_count);
    put_box(&mut bytes, kind::MOOF, |out| {
        put_full_box(out, kind::MFHD, 0, 0, |out| put_u32(out, sequence_number));
        for part in parts {
            put_box(out, kind::TRAF, |out| data_offset_positions.push(put_part(out, part)));
        }
    });
    let mut data_offset = bytes.len() + BOX_HEADER_LEN;
    for (position, part) in data_offset_positions.into_iter().zip(parts) {
        bytes[position..position + 4].copy_from_slice(&to_u32(data_offset).to_be_bytes());
        data_offset += part.samples.data.len();
    }

    let data_len: usize = parts.iter().map(|part| part.samples.data.len()).sum();
    put_u32(&mut bytes, to_u32(BOX_HEADER_LEN + data_len));
    bytes.extend_from_slice(&kind::MDAT);
    bytes
}

/// Writes the content of a `traf`. Returns where to write the offset of its data.
fn put_part(out: &mut Vec<u8>, part: &Part<'_>) -> usize {
    const DEFAULT_BASE_IS_MOOF: u32 = 0x02_0000;
    const HAS_DEFAULT_FLAGS: u32 = 0x20;
    const HAS_DATA_OFFSET: u32 = 0x1;
    const HAS_FIRST_SAMPLE_FLAGS: u32 = 0x4;
    const HAS_DURATIONS: u32 = 0x100;
    const HAS_SIZES: u32 = 0x200;

    let samples = part.samples;
    let is_video = matches!(part.kind, TrackKind::Video(_));
    put_full_box(out, kind::TFHD, 0, DEFAULT_BASE_IS_MOOF | HAS_DEFAULT_FLAGS, |out| {
        put_u32(out, part.track_id);
        put_u32(out, part.kind.sample_flags());
    });
    put_full_box(out, kind::TFDT, 1, 0, |out| put_u64(out, samples.start));
    let mut flags = HAS_DATA_OFFSET | HAS_DURATIONS | HAS_SIZES;
    if is_video {
        flags |= HAS_FIRST_SAMPLE_FLAGS;
    }
    let mut data_offset_position = 0;
    put_full_box(out, kind::TRUN, 0, flags, |out| {
        put_u32(out, to_u32(samples.samples.len()));
        data_offset_position = out.len();
        put_u32(out, 0);
        if is_video {
            put_u32(
                out,
                if samples.starts_with_keyframe {
                    KEY_SAMPLE_FLAGS
                } else {
                    DELTA_SAMPLE_FLAGS
                },
            );
        }
        for sample in &samples.samples {
            put_u32(out, sample.duration);
            put_u32(out, sample.len);
        }
    });
    data_offset_position
}
