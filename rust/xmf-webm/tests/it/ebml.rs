//! Minimal EBML reader and writer, independent from the ones in the crate so that they check each other.

use std::ops::Range;

pub(crate) const EBML: u32 = 0x1A45_DFA3;
pub(crate) const DOC_TYPE: u32 = 0x4282;
pub(crate) const VOID: u32 = 0xEC;
pub(crate) const SEGMENT: u32 = 0x1853_8067;
pub(crate) const SEEK_HEAD: u32 = 0x114D_9B74;
pub(crate) const SEEK: u32 = 0x4DBB;
pub(crate) const SEEK_ID: u32 = 0x53AB;
pub(crate) const SEEK_POSITION: u32 = 0x53AC;
pub(crate) const INFO: u32 = 0x1549_A966;
pub(crate) const TIMECODE_SCALE: u32 = 0x2A_D7B1;
pub(crate) const DURATION: u32 = 0x4489;
pub(crate) const DATE_UTC: u32 = 0x4461;
pub(crate) const TITLE: u32 = 0x7BA9;
pub(crate) const MUXING_APP: u32 = 0x4D80;
pub(crate) const WRITING_APP: u32 = 0x5741;
pub(crate) const CLUSTER: u32 = 0x1F43_B675;
pub(crate) const TIMECODE: u32 = 0xE7;
pub(crate) const SIMPLE_BLOCK: u32 = 0xA3;
pub(crate) const BLOCK_GROUP: u32 = 0xA0;
pub(crate) const BLOCK: u32 = 0xA1;
pub(crate) const BLOCK_DURATION: u32 = 0x9B;
pub(crate) const REFERENCE_BLOCK: u32 = 0xFB;
pub(crate) const DISCARD_PADDING: u32 = 0x75A2;
pub(crate) const TRACKS: u32 = 0x1654_AE6B;
pub(crate) const TRACK_ENTRY: u32 = 0xAE;
pub(crate) const TRACK_NUMBER: u32 = 0xD7;
pub(crate) const TRACK_UID: u32 = 0x73C5;
pub(crate) const TRACK_TYPE: u32 = 0x83;
pub(crate) const FLAG_DEFAULT: u32 = 0x88;
pub(crate) const FLAG_FORCED: u32 = 0x55AA;
pub(crate) const DEFAULT_DURATION: u32 = 0x23_E383;
pub(crate) const LANGUAGE: u32 = 0x22_B59C;
pub(crate) const LANGUAGE_BCP47: u32 = 0x22_B59D;
pub(crate) const NAME: u32 = 0x536E;
pub(crate) const CODEC_ID: u32 = 0x86;
pub(crate) const CODEC_PRIVATE: u32 = 0x63A2;
pub(crate) const CODEC_DELAY: u32 = 0x56AA;
pub(crate) const SEEK_PRE_ROLL: u32 = 0x56BB;
pub(crate) const CONTENT_ENCODINGS: u32 = 0x6D80;
pub(crate) const CONTENT_ENCODING: u32 = 0x6240;
pub(crate) const CONTENT_ENCODING_ORDER: u32 = 0x5031;
pub(crate) const CONTENT_ENCODING_SCOPE: u32 = 0x5032;
pub(crate) const CONTENT_ENCODING_TYPE: u32 = 0x5033;
pub(crate) const CONTENT_COMPRESSION: u32 = 0x5034;
pub(crate) const CONTENT_COMP_ALGO: u32 = 0x4254;
pub(crate) const CONTENT_COMP_SETTINGS: u32 = 0x4255;
pub(crate) const VIDEO: u32 = 0xE0;
pub(crate) const PIXEL_WIDTH: u32 = 0xB0;
pub(crate) const PIXEL_HEIGHT: u32 = 0xBA;
pub(crate) const PIXEL_CROP_BOTTOM: u32 = 0x54AA;
pub(crate) const PIXEL_CROP_RIGHT: u32 = 0x54DD;
pub(crate) const DISPLAY_UNIT: u32 = 0x54B2;
pub(crate) const DISPLAY_WIDTH: u32 = 0x54B0;
pub(crate) const DISPLAY_HEIGHT: u32 = 0x54BA;
pub(crate) const STEREO_MODE: u32 = 0x53B8;
pub(crate) const COLOUR: u32 = 0x55B0;
pub(crate) const MATRIX_COEFFICIENTS: u32 = 0x55B1;
pub(crate) const RANGE: u32 = 0x55B9;
pub(crate) const TRANSFER_CHARACTERISTICS: u32 = 0x55BA;
pub(crate) const PRIMARIES: u32 = 0x55BB;
pub(crate) const PROJECTION: u32 = 0x7670;
pub(crate) const PROJECTION_TYPE: u32 = 0x7671;
pub(crate) const PROJECTION_PRIVATE: u32 = 0x7672;
pub(crate) const PROJECTION_POSE_YAW: u32 = 0x7673;
pub(crate) const AUDIO: u32 = 0xE1;
pub(crate) const SAMPLING_FREQUENCY: u32 = 0xB5;
pub(crate) const OUTPUT_SAMPLING_FREQUENCY: u32 = 0x78B5;
pub(crate) const CHANNELS: u32 = 0x9F;
pub(crate) const CUES: u32 = 0x1C53_BB6B;
pub(crate) const CUE_POINT: u32 = 0xBB;
pub(crate) const CUE_TIME: u32 = 0xB3;
pub(crate) const CUE_TRACK_POSITIONS: u32 = 0xB7;
pub(crate) const CUE_TRACK: u32 = 0xF7;
pub(crate) const CUE_CLUSTER_POSITION: u32 = 0xF1;
pub(crate) const CUE_BLOCK_NUMBER: u32 = 0x5378;
pub(crate) const TAGS: u32 = 0x1254_C367;
pub(crate) const TAG: u32 = 0x7373;
pub(crate) const SIMPLE_TAG: u32 = 0x67C8;
pub(crate) const TAG_NAME: u32 = 0x45A3;
pub(crate) const TAG_STRING: u32 = 0x4487;
pub(crate) const TAG_DEFAULT: u32 = 0x4484;
pub(crate) const TAG_BINARY: u32 = 0x4485;
pub(crate) const TARGETS: u32 = 0x63C0;
pub(crate) const TARGET_TYPE: u32 = 0x63CA;
pub(crate) const PREV_SIZE: u32 = 0xAB;
pub(crate) const BLOCK_ADDITIONS: u32 = 0x75A1;
pub(crate) const BLOCK_MORE: u32 = 0xA6;
pub(crate) const BLOCK_ADD_ID: u32 = 0xEE;
pub(crate) const BLOCK_ADDITIONAL: u32 = 0xA5;
pub(crate) const FLAG_ENABLED: u32 = 0xB9;
pub(crate) const FLAG_LACING: u32 = 0x9C;
pub(crate) const CODEC_NAME: u32 = 0x25_8688;
pub(crate) const MAX_BLOCK_ADDITION_ID: u32 = 0x55EE;
pub(crate) const BLOCK_ADDITION_MAPPING: u32 = 0x41E4;
pub(crate) const BLOCK_ADD_ID_VALUE: u32 = 0x41F0;
pub(crate) const BLOCK_ADD_ID_NAME: u32 = 0x41A4;
pub(crate) const BLOCK_ADD_ID_TYPE: u32 = 0x41E7;
pub(crate) const BLOCK_ADD_ID_EXTRA_DATA: u32 = 0x41ED;
pub(crate) const FLAG_INTERLACED: u32 = 0x9A;
pub(crate) const ASPECT_RATIO_TYPE: u32 = 0x54B3;
pub(crate) const ALPHA_MODE: u32 = 0x53C0;
pub(crate) const CHAPTERS: u32 = 0x1043_A770;
pub(crate) const EDITION_ENTRY: u32 = 0x45B9;
pub(crate) const CHAPTER_ATOM: u32 = 0xB6;
pub(crate) const CHAPTER_STRING_UID: u32 = 0x5654;
pub(crate) const CHAPTER_TIME_START: u32 = 0x91;
pub(crate) const CHAPTER_DISPLAY: u32 = 0x80;
pub(crate) const CHAP_STRING: u32 = 0x85;
pub(crate) const CHAP_COUNTRY: u32 = 0x437E;
pub(crate) const CUE_RELATIVE_POSITION: u32 = 0xF0;
pub(crate) const CUE_DURATION: u32 = 0xB2;

const MASTERS: [u32; 28] = [
    0x55D0, // The screen of HDR pictures.
    EBML,
    SEGMENT,
    SEEK_HEAD,
    SEEK,
    INFO,
    CLUSTER,
    BLOCK_GROUP,
    TRACKS,
    TRACK_ENTRY,
    VIDEO,
    COLOUR,
    PROJECTION,
    AUDIO,
    CUES,
    CUE_POINT,
    CUE_TRACK_POSITIONS,
    TAGS,
    TAG,
    SIMPLE_TAG,
    TARGETS,
    BLOCK_ADDITIONS,
    BLOCK_MORE,
    BLOCK_ADDITION_MAPPING,
    CHAPTERS,
    EDITION_ENTRY,
    CHAPTER_ATOM,
    CHAPTER_DISPLAY,
];

/// Element with offsets from the start of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Element {
    pub(crate) id: u32,
    pub(crate) offset: usize,
    pub(crate) payload: Range<usize>,
    pub(crate) has_unknown_size: bool,
    pub(crate) children: Vec<Element>,
}

/// Well-formed file. Reading panics on anything else.
#[derive(Debug, Clone)]
pub(crate) struct File {
    pub(crate) bytes: Vec<u8>,
    pub(crate) root: Vec<Element>,
}

/// Frame of a file, with its absolute timecode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReadFrame {
    pub(crate) track: u8,
    pub(crate) timecode: u64,
    pub(crate) is_keyframe: bool,
    pub(crate) data: Vec<u8>,
}

impl File {
    pub(crate) fn read(bytes: Vec<u8>) -> Self {
        let root = read_elements(&bytes, 0..bytes.len(), None);
        Self { bytes, root }
    }

    pub(crate) fn segment(&self) -> &Element {
        self.root.iter().find(|element| element.id == SEGMENT).expect("segment")
    }

    /// Returns the elements found by following `path` from the segment.
    pub(crate) fn all(&self, path: &[u32]) -> Vec<&Element> {
        path.iter().fold(vec![self.segment()], |parents, id| {
            parents
                .into_iter()
                .flat_map(|parent| parent.children.iter().filter(|child| child.id == *id))
                .collect()
        })
    }

    pub(crate) fn payload(&self, element: &Element) -> &[u8] {
        &self.bytes[element.payload.clone()]
    }

    pub(crate) fn payloads(&self, path: &[u32]) -> Vec<&[u8]> {
        self.all(path)
            .into_iter()
            .map(|element| self.payload(element))
            .collect()
    }

    pub(crate) fn uint(&self, element: &Element) -> u64 {
        self.payload(element)
            .iter()
            .fold(0, |value, byte| value << 8 | u64::from(*byte))
    }

    pub(crate) fn uints(&self, path: &[u32]) -> Vec<u64> {
        self.all(path).into_iter().map(|element| self.uint(element)).collect()
    }

    pub(crate) fn floats(&self, path: &[u32]) -> Vec<f32> {
        self.payloads(path)
            .into_iter()
            .map(|bytes| f32::from_be_bytes(bytes.try_into().expect("32-bit float")))
            .collect()
    }

    /// Offsets of the clusters from the start of the segment payload, as stored in cues.
    pub(crate) fn cluster_positions(&self) -> Vec<u64> {
        let origin = self.segment().payload.start;
        self.all(&[CLUSTER])
            .into_iter()
            .map(|cluster| (cluster.offset - origin) as u64)
            .collect()
    }

    /// Frames of each cluster.
    pub(crate) fn clusters(&self) -> Vec<Vec<ReadFrame>> {
        self.all(&[CLUSTER])
            .into_iter()
            .map(|cluster| self.cluster_frames(cluster))
            .collect()
    }

    pub(crate) fn frames(&self) -> Vec<ReadFrame> {
        self.clusters().into_iter().flatten().collect()
    }

    fn cluster_frames(&self, cluster: &Element) -> Vec<ReadFrame> {
        let mut timecode = None;
        let mut frames = Vec::new();
        for child in &cluster.children {
            let (block, is_keyframe) = match child.id {
                TIMECODE => {
                    timecode = Some(self.uint(child));
                    continue;
                }
                SIMPLE_BLOCK => (child, None),
                BLOCK_GROUP => {
                    let block = child.children.iter().find(|child| child.id == BLOCK).expect("block");
                    let has_reference = child.children.iter().any(|child| child.id == REFERENCE_BLOCK);
                    (block, Some(!has_reference))
                }
                _ => continue,
            };
            let [track, timecode_high, timecode_low, flags, data @ ..] = self.payload(block) else {
                panic!("block is too short");
            };
            assert_eq!(track & 0x80, 0x80, "track number on more than one byte");
            assert_eq!(flags & 0x7F, 0, "unexpected flags {flags:#x}");
            let relative_timecode = i16::from_be_bytes([*timecode_high, *timecode_low]);
            frames.push(ReadFrame {
                track: track & 0x7F,
                timecode: timecode
                    .expect("cluster timecode")
                    .checked_add_signed(relative_timecode.into())
                    .expect("timecode"),
                is_keyframe: is_keyframe.unwrap_or(flags & 0x80 != 0),
                data: data.to_vec(),
            });
        }
        frames
    }
}

fn read_elements(bytes: &[u8], range: Range<usize>, live_parent: Option<u32>) -> Vec<Element> {
    let mut elements = Vec::new();
    let mut offset = range.start;
    while offset < range.end {
        let id_len = vint_len(bytes[offset]);
        let id = bytes[offset..offset + id_len]
            .iter()
            .fold(0, |id, byte| id << 8 | u32::from(*byte));
        if live_parent == Some(CLUSTER) && matches!(id, CLUSTER | CUES) {
            break;
        }

        let size_offset = offset + id_len;
        let size_len = vint_len(bytes[size_offset]);
        let start = size_offset + size_len;
        let mask = u64::MAX >> (64 - 7 * size_len);
        let size = bytes[size_offset..start]
            .iter()
            .fold(0, |size, byte| size << 8 | u64::from(*byte))
            & mask;
        let has_unknown_size = size == mask;
        let mut end = if has_unknown_size {
            range.end
        } else {
            start + usize::try_from(size).expect("element size")
        };
        assert!(end <= range.end, "element {id:#X} at {offset} overlaps its parent");

        let children = if MASTERS.contains(&id) {
            read_elements(bytes, start..end, has_unknown_size.then_some(id))
        } else {
            Vec::new()
        };
        if has_unknown_size {
            end = children.last().map_or(start, |child| child.payload.end);
        }
        elements.push(Element {
            id,
            offset,
            payload: start..end,
            has_unknown_size,
            children,
        });
        offset = end;
    }
    elements
}

fn vint_len(first_byte: u8) -> usize {
    assert_ne!(first_byte, 0, "integer on more than 8 bytes");
    first_byte.leading_zeros() as usize + 1
}

/// Encodes an element with an 8-byte size.
pub(crate) fn element(id: u32, payload: &[u8]) -> Vec<u8> {
    let size = 1 << 56 | payload.len() as u64;
    raw_element(id, &size.to_be_bytes(), payload)
}

/// Encodes an element whose end is not known.
pub(crate) fn live_element(id: u32, payload: &[u8]) -> Vec<u8> {
    raw_element(id, &[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF], payload)
}

pub(crate) fn raw_element(id: u32, size: &[u8], payload: &[u8]) -> Vec<u8> {
    let id_bytes = id.to_be_bytes();
    let id_start = id_bytes.iter().position(|byte| *byte != 0).expect("element ID");
    [&id_bytes[id_start..], size, payload].concat()
}

pub(crate) fn uint(id: u32, value: u64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

pub(crate) fn float(id: u32, value: f64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}
