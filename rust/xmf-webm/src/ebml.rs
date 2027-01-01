//! EBML encoding, with the same choice of field widths as libwebm.

/// Size field of an element whose size is not known yet. Always 8 bytes, so that the size can be patched in place.
pub(crate) const UNKNOWN_SIZE: [u8; 8] = [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];

/// Size of the smallest Void element.
pub(crate) const SMALLEST_VOID: usize = 2;

/// IDs of elements that can be in the segment or its clusters, and that this crate ignores.
pub(crate) mod other_id {
    pub(crate) const CRC_32: u32 = 0xBF;
    pub(crate) const SILENT_TRACKS: u32 = 0x5854;
    pub(crate) const POSITION: u32 = 0xA7;
    pub(crate) const ENCRYPTED_BLOCK: u32 = 0xAF;
}

/// Element IDs that are only for Matroska files, where this crate writes them.
pub(crate) mod matroska_id {
    pub(crate) const FLAG_HEARING_IMPAIRED: u32 = 0x55AB;
    pub(crate) const FLAG_VISUAL_IMPAIRED: u32 = 0x55AC;
    pub(crate) const FLAG_TEXT_DESCRIPTIONS: u32 = 0x55AD;
    pub(crate) const FLAG_ORIGINAL: u32 = 0x55AE;
    pub(crate) const FLAG_COMMENTARY: u32 = 0x55AF;
    pub(crate) const FIELD_ORDER: u32 = 0x9D;
    pub(crate) const ATTACHMENT_LINK: u32 = 0x7446;

    pub(crate) const EDITION_UID: u32 = 0x45BC;
    pub(crate) const EDITION_FLAG_HIDDEN: u32 = 0x45BD;
    pub(crate) const EDITION_FLAG_DEFAULT: u32 = 0x45DB;
    pub(crate) const EDITION_FLAG_ORDERED: u32 = 0x45DD;
    pub(crate) const CHAPTER_FLAG_ENABLED: u32 = 0x4598;
    pub(crate) const CHAPTER_SEGMENT_UID: u32 = 0x6E67;

    pub(crate) const SEGMENT_UID: u32 = 0x73A4;
    pub(crate) const SEGMENT_FILE_NAME: u32 = 0x7384;
    pub(crate) const PREVIOUS_UID: u32 = 0x003C_B923;
    pub(crate) const PREVIOUS_FILE_NAME: u32 = 0x003C_83AB;
    pub(crate) const NEXT_UID: u32 = 0x003E_B923;
    pub(crate) const NEXT_FILE_NAME: u32 = 0x003E_83BB;
    pub(crate) const SEGMENT_FAMILY: u32 = 0x4444;

    pub(crate) const FILE_UID: u32 = 0x46AE;
}

/// Element IDs, including their length marker.
pub(crate) mod id {
    pub(crate) const EBML: u32 = 0x1A45_DFA3;
    pub(crate) const EBML_VERSION: u32 = 0x4286;
    pub(crate) const EBML_READ_VERSION: u32 = 0x42F7;
    pub(crate) const EBML_MAX_ID_LENGTH: u32 = 0x42F2;
    pub(crate) const EBML_MAX_SIZE_LENGTH: u32 = 0x42F3;
    pub(crate) const DOC_TYPE: u32 = 0x4282;
    pub(crate) const DOC_TYPE_VERSION: u32 = 0x4287;
    pub(crate) const DOC_TYPE_READ_VERSION: u32 = 0x4285;
    pub(crate) const VOID: u32 = 0xEC;

    pub(crate) const SEGMENT: u32 = 0x1853_8067;
    pub(crate) const SEEK_HEAD: u32 = 0x114D_9B74;
    pub(crate) const SEEK: u32 = 0x4DBB;
    pub(crate) const SEEK_ID: u32 = 0x53AB;
    pub(crate) const SEEK_POSITION: u32 = 0x53AC;

    pub(crate) const INFO: u32 = 0x1549_A966;
    pub(crate) const TIMECODE_SCALE: u32 = 0x002A_D7B1;
    pub(crate) const DURATION: u32 = 0x4489;
    pub(crate) const DATE_UTC: u32 = 0x4461;
    pub(crate) const TITLE: u32 = 0x7BA9;
    pub(crate) const MUXING_APP: u32 = 0x4D80;
    pub(crate) const WRITING_APP: u32 = 0x5741;

    pub(crate) const CLUSTER: u32 = 0x1F43_B675;
    pub(crate) const TIMECODE: u32 = 0xE7;
    pub(crate) const PREV_SIZE: u32 = 0xAB;
    pub(crate) const SIMPLE_BLOCK: u32 = 0xA3;
    pub(crate) const BLOCK_GROUP: u32 = 0xA0;
    pub(crate) const BLOCK: u32 = 0xA1;
    pub(crate) const BLOCK_ADDITIONS: u32 = 0x75A1;
    pub(crate) const BLOCK_MORE: u32 = 0xA6;
    pub(crate) const BLOCK_ADD_ID: u32 = 0xEE;
    pub(crate) const BLOCK_ADDITIONAL: u32 = 0xA5;
    pub(crate) const BLOCK_DURATION: u32 = 0x9B;
    pub(crate) const REFERENCE_BLOCK: u32 = 0xFB;
    pub(crate) const DISCARD_PADDING: u32 = 0x75A2;

    pub(crate) const TRACKS: u32 = 0x1654_AE6B;
    pub(crate) const TRACK_ENTRY: u32 = 0xAE;
    pub(crate) const TRACK_NUMBER: u32 = 0xD7;
    pub(crate) const TRACK_UID: u32 = 0x73C5;
    pub(crate) const TRACK_TYPE: u32 = 0x83;
    pub(crate) const FLAG_ENABLED: u32 = 0xB9;
    pub(crate) const FLAG_DEFAULT: u32 = 0x88;
    pub(crate) const FLAG_FORCED: u32 = 0x55AA;
    pub(crate) const FLAG_LACING: u32 = 0x9C;
    pub(crate) const DEFAULT_DURATION: u32 = 0x0023_E383;
    pub(crate) const NAME: u32 = 0x536E;
    pub(crate) const LANGUAGE: u32 = 0x0022_B59C;
    pub(crate) const LANGUAGE_BCP47: u32 = 0x0022_B59D;
    pub(crate) const CODEC_ID: u32 = 0x86;
    pub(crate) const CODEC_PRIVATE: u32 = 0x63A2;
    pub(crate) const CODEC_NAME: u32 = 0x0025_8688;
    pub(crate) const CODEC_DELAY: u32 = 0x56AA;
    pub(crate) const SEEK_PRE_ROLL: u32 = 0x56BB;
    pub(crate) const MAX_BLOCK_ADDITION_ID: u32 = 0x55EE;
    pub(crate) const BLOCK_ADDITION_MAPPING: u32 = 0x41E4;
    pub(crate) const BLOCK_ADD_ID_VALUE: u32 = 0x41F0;
    pub(crate) const BLOCK_ADD_ID_NAME: u32 = 0x41A4;
    pub(crate) const BLOCK_ADD_ID_TYPE: u32 = 0x41E7;
    pub(crate) const BLOCK_ADD_ID_EXTRA_DATA: u32 = 0x41ED;

    pub(crate) const CONTENT_ENCODINGS: u32 = 0x6D80;
    pub(crate) const CONTENT_ENCODING: u32 = 0x6240;
    pub(crate) const CONTENT_ENCODING_ORDER: u32 = 0x5031;
    pub(crate) const CONTENT_ENCODING_SCOPE: u32 = 0x5032;
    pub(crate) const CONTENT_ENCODING_TYPE: u32 = 0x5033;
    pub(crate) const CONTENT_COMPRESSION: u32 = 0x5034;
    pub(crate) const CONTENT_COMP_ALGO: u32 = 0x4254;
    pub(crate) const CONTENT_COMP_SETTINGS: u32 = 0x4255;
    pub(crate) const CONTENT_ENCRYPTION: u32 = 0x5035;
    pub(crate) const CONTENT_ENC_ALGO: u32 = 0x47E1;
    pub(crate) const CONTENT_ENC_KEY_ID: u32 = 0x47E2;
    pub(crate) const CONTENT_ENC_AES_SETTINGS: u32 = 0x47E7;
    pub(crate) const AES_SETTINGS_CIPHER_MODE: u32 = 0x47E8;

    pub(crate) const VIDEO: u32 = 0xE0;
    pub(crate) const FLAG_INTERLACED: u32 = 0x9A;
    pub(crate) const PIXEL_WIDTH: u32 = 0xB0;
    pub(crate) const PIXEL_HEIGHT: u32 = 0xBA;
    pub(crate) const PIXEL_CROP_BOTTOM: u32 = 0x54AA;
    pub(crate) const PIXEL_CROP_TOP: u32 = 0x54BB;
    pub(crate) const PIXEL_CROP_LEFT: u32 = 0x54CC;
    pub(crate) const PIXEL_CROP_RIGHT: u32 = 0x54DD;
    pub(crate) const DISPLAY_WIDTH: u32 = 0x54B0;
    pub(crate) const DISPLAY_HEIGHT: u32 = 0x54BA;
    pub(crate) const DISPLAY_UNIT: u32 = 0x54B2;
    pub(crate) const ASPECT_RATIO_TYPE: u32 = 0x54B3;
    pub(crate) const STEREO_MODE: u32 = 0x53B8;
    pub(crate) const ALPHA_MODE: u32 = 0x53C0;
    pub(crate) const FRAME_RATE: u32 = 0x0023_83E3;

    pub(crate) const COLOUR: u32 = 0x55B0;
    pub(crate) const MATRIX_COEFFICIENTS: u32 = 0x55B1;
    pub(crate) const BITS_PER_CHANNEL: u32 = 0x55B2;
    pub(crate) const CHROMA_SUBSAMPLING_HORZ: u32 = 0x55B3;
    pub(crate) const CHROMA_SUBSAMPLING_VERT: u32 = 0x55B4;
    pub(crate) const CB_SUBSAMPLING_HORZ: u32 = 0x55B5;
    pub(crate) const CB_SUBSAMPLING_VERT: u32 = 0x55B6;
    pub(crate) const CHROMA_SITING_HORZ: u32 = 0x55B7;
    pub(crate) const CHROMA_SITING_VERT: u32 = 0x55B8;
    pub(crate) const RANGE: u32 = 0x55B9;
    pub(crate) const TRANSFER_CHARACTERISTICS: u32 = 0x55BA;
    pub(crate) const PRIMARIES: u32 = 0x55BB;
    pub(crate) const MAX_CLL: u32 = 0x55BC;
    pub(crate) const MAX_FALL: u32 = 0x55BD;

    pub(crate) const MASTERING_METADATA: u32 = 0x55D0;
    pub(crate) const PRIMARY_R_CHROMATICITY_X: u32 = 0x55D1;
    pub(crate) const PRIMARY_R_CHROMATICITY_Y: u32 = 0x55D2;
    pub(crate) const PRIMARY_G_CHROMATICITY_X: u32 = 0x55D3;
    pub(crate) const PRIMARY_G_CHROMATICITY_Y: u32 = 0x55D4;
    pub(crate) const PRIMARY_B_CHROMATICITY_X: u32 = 0x55D5;
    pub(crate) const PRIMARY_B_CHROMATICITY_Y: u32 = 0x55D6;
    pub(crate) const WHITE_POINT_CHROMATICITY_X: u32 = 0x55D7;
    pub(crate) const WHITE_POINT_CHROMATICITY_Y: u32 = 0x55D8;
    pub(crate) const LUMINANCE_MAX: u32 = 0x55D9;
    pub(crate) const LUMINANCE_MIN: u32 = 0x55DA;

    pub(crate) const PROJECTION: u32 = 0x7670;
    pub(crate) const PROJECTION_TYPE: u32 = 0x7671;
    pub(crate) const PROJECTION_PRIVATE: u32 = 0x7672;
    pub(crate) const PROJECTION_POSE_YAW: u32 = 0x7673;
    pub(crate) const PROJECTION_POSE_PITCH: u32 = 0x7674;
    pub(crate) const PROJECTION_POSE_ROLL: u32 = 0x7675;

    pub(crate) const AUDIO: u32 = 0xE1;
    pub(crate) const SAMPLING_FREQUENCY: u32 = 0xB5;
    pub(crate) const OUTPUT_SAMPLING_FREQUENCY: u32 = 0x78B5;
    pub(crate) const CHANNELS: u32 = 0x9F;
    pub(crate) const BIT_DEPTH: u32 = 0x6264;

    pub(crate) const CHAPTERS: u32 = 0x1043_A770;
    pub(crate) const EDITION_ENTRY: u32 = 0x45B9;
    pub(crate) const CHAPTER_ATOM: u32 = 0xB6;
    pub(crate) const CHAPTER_UID: u32 = 0x73C4;
    pub(crate) const CHAPTER_STRING_UID: u32 = 0x5654;
    pub(crate) const CHAPTER_TIME_START: u32 = 0x91;
    pub(crate) const CHAPTER_TIME_END: u32 = 0x92;
    pub(crate) const CHAPTER_FLAG_HIDDEN: u32 = 0x98;
    pub(crate) const CHAPTER_DISPLAY: u32 = 0x80;
    pub(crate) const CHAP_STRING: u32 = 0x85;
    pub(crate) const CHAP_LANGUAGE: u32 = 0x437C;
    pub(crate) const CHAP_LANGUAGE_BCP47: u32 = 0x437D;
    pub(crate) const CHAP_COUNTRY: u32 = 0x437E;

    pub(crate) const ATTACHMENTS: u32 = 0x1941_A469;
    pub(crate) const ATTACHED_FILE: u32 = 0x61A7;
    pub(crate) const FILE_DESCRIPTION: u32 = 0x467E;
    pub(crate) const FILE_NAME: u32 = 0x466E;
    pub(crate) const FILE_MEDIA_TYPE: u32 = 0x4660;
    pub(crate) const FILE_DATA: u32 = 0x465C;

    pub(crate) const CUES: u32 = 0x1C53_BB6B;
    pub(crate) const CUE_POINT: u32 = 0xBB;
    pub(crate) const CUE_TIME: u32 = 0xB3;
    pub(crate) const CUE_TRACK_POSITIONS: u32 = 0xB7;
    pub(crate) const CUE_TRACK: u32 = 0xF7;
    pub(crate) const CUE_CLUSTER_POSITION: u32 = 0xF1;
    pub(crate) const CUE_RELATIVE_POSITION: u32 = 0xF0;
    pub(crate) const CUE_DURATION: u32 = 0xB2;
    pub(crate) const CUE_BLOCK_NUMBER: u32 = 0x5378;

    pub(crate) const TAGS: u32 = 0x1254_C367;
    pub(crate) const TAG: u32 = 0x7373;
    pub(crate) const SIMPLE_TAG: u32 = 0x67C8;
    pub(crate) const TAG_NAME: u32 = 0x45A3;
    pub(crate) const TAG_DEFAULT: u32 = 0x4484;
    pub(crate) const TAG_STRING: u32 = 0x4487;
    pub(crate) const TAG_BINARY: u32 = 0x4485;
    pub(crate) const TAG_LANGUAGE: u32 = 0x447A;
    pub(crate) const TAG_LANGUAGE_BCP47: u32 = 0x447B;
    pub(crate) const TARGETS: u32 = 0x63C0;
    pub(crate) const TARGET_TYPE_VALUE: u32 = 0x68CA;
    pub(crate) const TARGET_TYPE: u32 = 0x63CA;
    pub(crate) const TAG_TRACK_UID: u32 = 0x63C5;
    pub(crate) const TAG_EDITION_UID: u32 = 0x63C9;
    pub(crate) const TAG_CHAPTER_UID: u32 = 0x63C4;
    pub(crate) const TAG_ATTACHMENT_UID: u32 = 0x63C6;
}

/// Bytes needed for an unsigned integer. Zero takes one byte.
pub(crate) fn uint_len(value: u64) -> usize {
    (1..8).find(|len| value < 1 << (8 * len)).unwrap_or(8)
}

/// Bytes needed for a size field. The all-ones value of each width is reserved for unknown sizes.
fn size_len(size: u64) -> usize {
    (1..8).find(|len| size < (1 << (7 * len)) - 1).unwrap_or(8)
}

fn put_be(out: &mut Vec<u8>, value: u64, len: usize) {
    out.extend_from_slice(&value.to_be_bytes()[8 - len..]);
}

pub(crate) fn put_id(out: &mut Vec<u8>, id: u32) {
    let id = u64::from(id);
    put_be(out, id, uint_len(id));
}

pub(crate) fn put_size(out: &mut Vec<u8>, size: usize) {
    put_size_on(out, size, size_len(size as u64));
}

/// Writes a size that memory does not limit. It must be below 2^56.
pub(crate) fn put_long_size(out: &mut Vec<u8>, size: u64) {
    let len = size_len(size);
    put_be(out, size | 1 << (7 * len), len);
}

/// Writes a size on `len` bytes, which must be enough.
fn put_size_on(out: &mut Vec<u8>, size: usize, len: usize) {
    put_be(out, size as u64 | 1 << (7 * len), len);
}

/// Encodes a size on 8 bytes, to replace [`UNKNOWN_SIZE`].
pub(crate) fn fixed_size(size: u64) -> [u8; 8] {
    (size | 1 << 56).to_be_bytes()
}

pub(crate) fn put_uint(out: &mut Vec<u8>, id: u32, value: u64) {
    let len = uint_len(value);
    put_id(out, id);
    put_size(out, len);
    put_be(out, value, len);
}

pub(crate) fn put_int(out: &mut Vec<u8>, id: u32, value: i64) {
    // One more bit than the magnitude, for the sign.
    let magnitude = if value < 0 { !value } else { value };
    let len = uint_len(magnitude.unsigned_abs() << 1);
    put_id(out, id);
    put_size(out, len);
    out.extend_from_slice(&value.to_be_bytes()[8 - len..]);
}

pub(crate) fn put_float(out: &mut Vec<u8>, id: u32, value: f32) {
    put_bytes(out, id, &value.to_be_bytes());
}

/// Dates are nanoseconds since 2001-01-01T00:00:00 UTC, always on 8 bytes.
pub(crate) fn put_date(out: &mut Vec<u8>, id: u32, value: i64) {
    put_bytes(out, id, &value.to_be_bytes());
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, id: u32, value: &[u8]) {
    put_id(out, id);
    put_size(out, value.len());
    out.extend_from_slice(value);
}

/// Writes a master element whose children are written by `children`.
pub(crate) fn put_master(out: &mut Vec<u8>, id: u32, children: impl FnOnce(&mut Vec<u8>)) {
    let mut payload = Vec::new();
    children(&mut payload);
    put_bytes(out, id, &payload);
}

/// Writes a Void element that takes exactly `total` bytes, which must be at least 2.
pub(crate) fn put_void(out: &mut Vec<u8>, total: usize) {
    debug_assert!(total >= 2, "unsupported Void size: {total}");
    // With the shortest size field, some totals above 127 cannot be reached.
    let size_len = if total <= 127 { 1 } else { 8 };
    let payload = total - 1 - size_len;
    put_id(out, id::VOID);
    put_size_on(out, payload, size_len);
    out.resize(out.len() + payload, 0);
}

/// Encodes an element that takes exactly `total` bytes with the Void that follows it, or `None` if it is too large.
pub(crate) fn encode_in_room(id: u32, payload: &[u8], total: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    put_bytes(&mut out, id, payload);
    match total.checked_sub(out.len())? {
        0 => {}
        1 => {
            // No element is that small, hence the size field takes the byte. It is never the largest one already.
            out.clear();
            put_id(&mut out, id);
            put_size_on(&mut out, payload.len(), size_len(payload.len() as u64) + 1);
            out.extend_from_slice(payload);
        }
        left => put_void(&mut out, left),
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(put: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut out = Vec::new();
        put(&mut out);
        out
    }

    #[test]
    fn sizes_never_use_the_reserved_all_ones_value() {
        let cases: [(usize, &[u8]); 7] = [
            (0, &[0x80]),
            (126, &[0xFE]),
            (127, &[0x40, 0x7F]),
            (16_382, &[0x7F, 0xFE]),
            (16_383, &[0x20, 0x3F, 0xFF]),
            (2_097_150, &[0x3F, 0xFF, 0xFE]),
            (2_097_151, &[0x10, 0x1F, 0xFF, 0xFF]),
        ];
        for (size, expected) in cases {
            assert_eq!(encode(|out| put_size(out, size)), expected, "size {size}");
        }
        assert_eq!(size_len((1 << 49) - 2), 7);
        assert_eq!(size_len((1 << 49) - 1), 8);
        assert_eq!(fixed_size(0x4C_8EC6), [0x01, 0, 0, 0, 0, 0x4C, 0x8E, 0xC6]);
    }

    #[test]
    fn unsigned_integers_use_the_fewest_bytes() {
        let cases: [(u64, &[u8]); 5] = [
            (0, &[0xE7, 0x81, 0x00]),
            (255, &[0xE7, 0x81, 0xFF]),
            (256, &[0xE7, 0x82, 0x01, 0x00]),
            (1_000_000, &[0xE7, 0x83, 0x0F, 0x42, 0x40]),
            (u64::MAX, &[0xE7, 0x88, 255, 255, 255, 255, 255, 255, 255, 255]),
        ];
        for (value, expected) in cases {
            assert_eq!(
                encode(|out| put_uint(out, id::TIMECODE, value)),
                expected,
                "value {value}"
            );
        }
    }

    #[test]
    fn signed_integers_keep_their_sign_bit() {
        let cases: [(i64, &[u8]); 7] = [
            (0, &[0]),
            (127, &[0x7F]),
            (128, &[0x00, 0x80]),
            (-1, &[0xFF]),
            (-128, &[0x80]),
            (-129, &[0xFF, 0x7F]),
            (i64::MIN, &[0x80, 0, 0, 0, 0, 0, 0, 0]),
        ];
        for (value, expected) in cases {
            let encoded = encode(|out| put_int(out, id::REFERENCE_BLOCK, value));
            assert_eq!(&encoded[2..], expected, "value {value}");
            assert_eq!(usize::from(encoded[1] & 0x7F), expected.len(), "value {value}");
        }
    }

    #[test]
    fn void_elements_have_the_requested_total_size() {
        for total in [2, 3, 110, 127, 128, 129, 130, 20_000] {
            assert_eq!(encode(|out| put_void(out, total)).len(), total);
        }
    }

    #[test]
    fn elements_fill_their_room() {
        let payload = [7; 126];
        assert_eq!(encode_in_room(id::CUES, &payload, 130), None);
        for total in [131, 132, 133, 134, 300] {
            let encoded = encode_in_room(id::CUES, &payload, total).expect("the element fits");
            assert_eq!(encoded.len(), total);
        }
        let encoded = encode_in_room(id::CUES, &payload, 132).expect("the element fits");
        assert_eq!(encoded[..6], [0x1C, 0x53, 0xBB, 0x6B, 0x40, 126]);
        let encoded = encode_in_room(id::CUES, &payload, 133).expect("the element fits");
        assert_eq!(encoded[131..], [0xEC, 0x80]);
    }

    #[test]
    fn master_elements_contain_their_children() {
        let encoded = encode(|out| {
            put_master(out, id::CUE_POINT, |out| {
                put_uint(out, id::CUE_TIME, 5);
                put_float(out, id::DURATION, 1.0);
            });
        });
        assert_eq!(
            encoded,
            [0xBB, 0x8A, 0xB3, 0x81, 0x05, 0x44, 0x89, 0x84, 0x3F, 0x80, 0x00, 0x00]
        );
    }
}
