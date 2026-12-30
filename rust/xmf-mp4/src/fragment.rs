//! Fragments: a few consecutive samples with their own index, which can be read as soon as they are written.

use crate::boxes::{kind, put_box, put_full_box, put_u32, put_u64, to_u32, BOX_HEADER_LEN};
use crate::movie::{DELTA_SAMPLE_FLAGS, KEY_SAMPLE_FLAGS, TRACK_ID};

/// Fragment that is not written yet.
#[derive(Debug, Default)]
pub(crate) struct Fragment {
    /// Time of the first sample, in units of the time scale.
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

impl Fragment {
    pub(crate) fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Encodes everything that goes before the data: a `moof`, and the start of an `mdat`.
    ///
    /// The data must be below 4 GiB.
    pub(crate) fn encode_header(&self, sequence_number: u32) -> Vec<u8> {
        const DEFAULT_BASE_IS_MOOF: u32 = 0x02_0000;
        const HAS_DEFAULT_FLAGS: u32 = 0x20;
        const HAS_DATA_OFFSET: u32 = 0x1;
        const HAS_FIRST_SAMPLE_FLAGS: u32 = 0x4;
        const HAS_DURATIONS: u32 = 0x100;
        const HAS_SIZES: u32 = 0x200;

        let mut data_offset_position = 0;
        let mut bytes = Vec::with_capacity(128 + 8 * self.samples.len());
        put_box(&mut bytes, kind::MOOF, |out| {
            put_full_box(out, kind::MFHD, 0, 0, |out| put_u32(out, sequence_number));
            put_box(out, kind::TRAF, |out| {
                put_full_box(out, kind::TFHD, 0, DEFAULT_BASE_IS_MOOF | HAS_DEFAULT_FLAGS, |out| {
                    put_u32(out, TRACK_ID);
                    put_u32(out, DELTA_SAMPLE_FLAGS);
                });
                put_full_box(out, kind::TFDT, 1, 0, |out| put_u64(out, self.start));
                let flags = HAS_DATA_OFFSET | HAS_FIRST_SAMPLE_FLAGS | HAS_DURATIONS | HAS_SIZES;
                put_full_box(out, kind::TRUN, 0, flags, |out| {
                    put_u32(out, to_u32(self.samples.len()));
                    data_offset_position = out.len();
                    put_u32(out, 0);
                    put_u32(
                        out,
                        if self.starts_with_keyframe {
                            KEY_SAMPLE_FLAGS
                        } else {
                            DELTA_SAMPLE_FLAGS
                        },
                    );
                    for sample in &self.samples {
                        put_u32(out, sample.duration);
                        put_u32(out, sample.len);
                    }
                });
            });
        });
        let data_offset = to_u32(bytes.len() + BOX_HEADER_LEN);
        bytes[data_offset_position..data_offset_position + 4].copy_from_slice(&data_offset.to_be_bytes());

        put_u32(&mut bytes, to_u32(BOX_HEADER_LEN + self.data.len()));
        bytes.extend_from_slice(&kind::MDAT);
        bytes
    }
}
