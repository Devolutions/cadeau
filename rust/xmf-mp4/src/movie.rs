//! Writes the boxes that describe a whole file: `ftyp` and `moov`.

use crate::boxes::{kind, put_box, put_full_box, put_u16, put_u32, put_u64, to_u32, FourCc};
use crate::codec::{entry_size, Codec};
use crate::header::Dimensions;
use crate::index::SampleIndex;

/// Number of the only track.
pub(crate) const TRACK_ID: u32 = 1;

/// Flags of a sample that depends on others: a player cannot start there.
pub(crate) const DELTA_SAMPLE_FLAGS: u32 = 0x0101_0000;

/// Flags of a key frame.
pub(crate) const KEY_SAMPLE_FLAGS: u32 = 0x0200_0000;

/// Transformation that changes nothing.
const IDENTITY_MATRIX: [u32; 9] = [1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30];

/// `und`, for undetermined, as three letters of 5 bits.
const UNDETERMINED_LANGUAGE: u16 = 0x55C4;

/// What a `moov` says besides its samples.
#[derive(Debug, Clone)]
pub(crate) struct TrackHeader {
    pub(crate) codec: Codec,
    /// Units per second of all the times and durations.
    pub(crate) timescale: u32,
    pub(crate) display: Display,
    /// Sample entries.
    pub(crate) descriptions: Vec<Vec<u8>>,
}

/// How to show the pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Display {
    /// Rotation and position.
    pub(crate) matrix: [u32; 9],
    /// Fixed point number with 16 bits after the point.
    pub(crate) width: u32,
    /// Fixed point number with 16 bits after the point.
    pub(crate) height: u32,
}

impl Display {
    /// Shows pictures as they are.
    fn new(size: Dimensions) -> Self {
        Self {
            matrix: IDENTITY_MATRIX,
            width: size.width.min(0xFFFF) << 16,
            height: size.height.min(0xFFFF) << 16,
        }
    }
}

impl TrackHeader {
    /// Creates the header of a track that has a single sample entry.
    pub(crate) fn new(codec: Codec, timescale: u32, entry: Vec<u8>) -> Self {
        Self {
            codec,
            timescale,
            display: Display::new(entry_size(&entry).unwrap_or(Dimensions::new(0, 0))),
            descriptions: vec![entry],
        }
    }

    /// Changes the type of the only sample entry.
    pub(crate) fn set_format(&mut self, format: FourCc) {
        if let [entry] = self.descriptions.as_mut_slice() {
            entry[4..8].copy_from_slice(&format);
        }
    }
}

pub(crate) fn encode_file_type(codec: Codec) -> Vec<u8> {
    let mut bytes = Vec::new();
    put_box(&mut bytes, kind::FTYP, |out| {
        out.extend_from_slice(b"isom");
        put_u32(out, 0x200);
        // `iso6` covers what the fragments need.
        for brand in [*b"isom", *b"iso6", codec.brand(), *b"mp41"] {
            out.extend_from_slice(&brand);
        }
    });
    bytes
}

/// Encodes a `moov` whose samples are in the fragments that follow it.
pub(crate) fn encode_fragmented_movie(track: &TrackHeader) -> Vec<u8> {
    let mut bytes = Vec::new();
    put_box(&mut bytes, kind::MOOV, |out| {
        put_movie(out, track, &SampleIndex::default());
        put_box(out, kind::MVEX, |out| {
            put_full_box(out, kind::TREX, 0, 0, |out| {
                put_u32(out, TRACK_ID);
                put_u32(out, 1); // First sample entry.
                put_u32(out, 0); // Duration.
                put_u32(out, 0); // Size.
                put_u32(out, DELTA_SAMPLE_FLAGS);
            });
        });
    });
    bytes
}

/// Encodes a `moov` that has the position of all the samples. Returns `None` if it is 4 GiB or more.
pub(crate) fn encode_movie(track: &TrackHeader, index: &SampleIndex) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    put_box(&mut bytes, kind::MOOV, |out| put_movie(out, track, index));
    u32::try_from(bytes.len()).is_ok().then_some(bytes)
}

fn put_movie(out: &mut Vec<u8>, track: &TrackHeader, index: &SampleIndex) {
    // The largest value means that the duration is unknown.
    let duration = index.duration();
    let version = u8::from(duration >= u64::from(u32::MAX));
    let put_time = |out: &mut Vec<u8>, time: u64| match u32::try_from(time) {
        Ok(time) if version == 0 => put_u32(out, time),
        _ => put_u64(out, time),
    };
    let put_dates = |out: &mut Vec<u8>| {
        put_time(out, 0); // Creation, unknown.
        put_time(out, 0); // Modification, unknown.
    };

    put_full_box(out, kind::MVHD, version, 0, |out| {
        put_dates(out);
        put_u32(out, track.timescale);
        put_time(out, duration);
        put_u32(out, 1 << 16); // Speed.
        put_u16(out, 1 << 8); // Volume.
        out.extend_from_slice(&[0; 10]);
        IDENTITY_MATRIX.iter().for_each(|value| put_u32(out, *value));
        out.extend_from_slice(&[0; 24]);
        put_u32(out, TRACK_ID + 1); // Next track.
    });
    put_box(out, kind::TRAK, |out| {
        const ENABLED_AND_IN_MOVIE: u32 = 3;
        put_full_box(out, kind::TKHD, version, ENABLED_AND_IN_MOVIE, |out| {
            put_dates(out);
            put_u32(out, TRACK_ID);
            put_u32(out, 0);
            put_time(out, duration);
            out.extend_from_slice(&[0; 16]); // Layer, group and volume.
            track.display.matrix.iter().for_each(|value| put_u32(out, *value));
            put_u32(out, track.display.width);
            put_u32(out, track.display.height);
        });
        put_box(out, kind::MDIA, |out| {
            put_full_box(out, kind::MDHD, version, 0, |out| {
                put_dates(out);
                put_u32(out, track.timescale);
                put_time(out, duration);
                put_u16(out, UNDETERMINED_LANGUAGE);
                put_u16(out, 0);
            });
            put_full_box(out, kind::HDLR, 0, 0, |out| {
                put_u32(out, 0);
                out.extend_from_slice(b"vide");
                out.extend_from_slice(&[0; 12]);
                out.extend_from_slice(b"VideoHandler\0");
            });
            put_box(out, kind::MINF, |out| {
                put_full_box(out, kind::VMHD, 0, 1, |out| out.extend_from_slice(&[0; 8]));
                put_box(out, kind::DINF, |out| {
                    put_full_box(out, kind::DREF, 0, 0, |out| {
                        const SAME_FILE: u32 = 1;
                        put_u32(out, 1);
                        put_full_box(out, kind::URL, 0, SAME_FILE, |_| {});
                    });
                });
                put_box(out, kind::STBL, |out| put_sample_tables(out, track, index));
            });
        });
    });
}

fn put_sample_tables(out: &mut Vec<u8>, track: &TrackHeader, index: &SampleIndex) {
    put_full_box(out, kind::STSD, 0, 0, |out| {
        put_u32(out, to_u32(track.descriptions.len()));
        track.descriptions.iter().for_each(|entry| out.extend_from_slice(entry));
    });
    put_full_box(out, kind::STTS, 0, 0, |out| {
        put_u32(out, to_u32(index.runs().len()));
        for run in index.runs() {
            put_u32(out, run.count);
            put_u32(out, run.duration);
        }
    });
    // Without this box, all the samples are key frames.
    if index.keyframes().len() < index.sizes().len() {
        put_full_box(out, kind::STSS, 0, 0, |out| {
            put_u32(out, to_u32(index.keyframes().len()));
            index.keyframes().iter().for_each(|number| put_u32(out, *number));
        });
    }

    let chunks = index.chunks();
    put_full_box(out, kind::STSC, 0, 0, |out| {
        let count_offset = out.len();
        put_u32(out, 0);
        let mut count = 0u32;
        let mut previous = None;
        for (number, chunk) in (1u32..).zip(chunks) {
            let entry = (chunk.sample_count, chunk.description + 1);
            if previous != Some(entry) {
                previous = Some(entry);
                count += 1;
                put_u32(out, number);
                put_u32(out, entry.0);
                put_u32(out, entry.1);
            }
        }
        out[count_offset..count_offset + 4].copy_from_slice(&count.to_be_bytes());
    });
    put_full_box(out, kind::STSZ, 0, 0, |out| {
        put_u32(out, 0); // Samples have different sizes.
        put_u32(out, index.len());
        index.sizes().iter().for_each(|size| put_u32(out, *size));
    });
    let is_large = chunks.iter().any(|chunk| u32::try_from(chunk.offset).is_err());
    put_full_box(out, if is_large { kind::CO64 } else { kind::STCO }, 0, 0, |out| {
        put_u32(out, to_u32(chunks.len()));
        for chunk in chunks {
            match u32::try_from(chunk.offset) {
                Ok(offset) if !is_large => put_u32(out, offset),
                _ => put_u64(out, chunk.offset),
            }
        }
    });
}
