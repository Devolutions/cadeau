//! Recordings to remux.

use std::path::PathBuf;
use std::{fs, process};

use crate::ebml::{
    self, element, float, live_element, raw_element, uint, AUDIO, BLOCK, BLOCK_GROUP, CHANNELS, CLUSTER, CODEC_DELAY,
    CODEC_ID, CODEC_PRIVATE, COLOUR, DISCARD_PADDING, DISPLAY_HEIGHT, DISPLAY_WIDTH, DOC_TYPE, DURATION, EBML, INFO,
    MATRIX_COEFFICIENTS, NAME, PIXEL_HEIGHT, PIXEL_WIDTH, PRIMARIES, PROJECTION, PROJECTION_POSE_YAW,
    PROJECTION_PRIVATE, PROJECTION_TYPE, RANGE, REFERENCE_BLOCK, SAMPLING_FREQUENCY, SEEK_PRE_ROLL, SEGMENT,
    SIMPLE_BLOCK, SIMPLE_TAG, STEREO_MODE, TAG, TAGS, TAG_NAME, TAG_STRING, TIMECODE, TIMECODE_SCALE, TRACKS,
    TRACK_ENTRY, TRACK_NUMBER, TRACK_TYPE, TRANSFER_CHARACTERISTICS, VIDEO, VOID,
};

pub(crate) const KEYFRAME: u8 = 0x80;
pub(crate) const DELTA: u8 = 0;

/// Recording made of raw pieces, so that each of them can be invalid.
#[derive(Debug, Clone)]
pub(crate) struct Recording {
    pub(crate) info: Vec<u8>,
    pub(crate) tracks: Vec<u8>,
    pub(crate) tags: Vec<u8>,
    pub(crate) clusters: Vec<Vec<u8>>,
    /// What follows the clusters.
    pub(crate) trailer: Vec<u8>,
    /// Whether the segment and its clusters have an unknown size.
    pub(crate) is_live: bool,
}

impl Recording {
    pub(crate) fn new(tracks: &[Vec<u8>], clusters: Vec<Vec<u8>>) -> Self {
        Self {
            info: element(INFO, &uint(TIMECODE_SCALE, 1_000_000)),
            tracks: element(TRACKS, &tracks.concat()),
            tags: Vec::new(),
            clusters,
            trailer: Vec::new(),
            is_live: false,
        }
    }

    pub(crate) fn live(mut self) -> Self {
        self.is_live = true;
        self
    }

    pub(crate) fn with_tags(mut self, tags: &[Vec<u8>]) -> Self {
        self.tags = element(TAGS, &tags.concat());
        self
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        self.encode_as("webm")
    }

    /// Encodes the file with another document type.
    pub(crate) fn encode_as(&self, document: &str) -> Vec<u8> {
        let encode = if self.is_live { live_element } else { element };
        let mut segment = [self.info.as_slice(), &self.tracks, &self.tags].concat();
        for cluster in &self.clusters {
            segment.extend(encode(CLUSTER, cluster));
        }
        segment.extend(&self.trailer);
        let mut file = element(EBML, &element(DOC_TYPE, document.as_bytes()));
        file.extend(encode(SEGMENT, &segment));
        file
    }
}

pub(crate) fn track(number: u64, kind: u64, codec: &[u8], settings: &[u8]) -> Vec<u8> {
    element(
        TRACK_ENTRY,
        &[
            uint(TRACK_NUMBER, number),
            uint(TRACK_TYPE, kind),
            element(CODEC_ID, codec),
            settings.to_vec(),
        ]
        .concat(),
    )
}

pub(crate) fn video_track(number: u64, settings: &[u8]) -> Vec<u8> {
    let size = [uint(PIXEL_WIDTH, 640), uint(PIXEL_HEIGHT, 480)].concat();
    track(number, 1, b"V_VP8", &element(VIDEO, &[&size, settings].concat()))
}

pub(crate) fn audio_track(number: u64) -> Vec<u8> {
    let settings = [
        uint(CODEC_DELAY, 6_500_000),
        uint(SEEK_PRE_ROLL, 80_000_000),
        element(CODEC_PRIVATE, b"OpusHead"),
        element(NAME, b"microphone\0\0"),
        element(
            AUDIO,
            &[float(SAMPLING_FREQUENCY, 44_100.5), uint(CHANNELS, 2)].concat(),
        ),
    ]
    .concat();
    track(number, 2, b"A_OPUS", &settings)
}

pub(crate) fn cluster(timecode: u64, blocks: &[Vec<u8>]) -> Vec<u8> {
    [uint(TIMECODE, timecode), blocks.concat()].concat()
}

pub(crate) fn block_payload(track: u8, timecode: i16, flags: u8, data: &[u8]) -> Vec<u8> {
    let [timecode_high, timecode_low] = timecode.to_be_bytes();
    [&[0x80 | track, timecode_high, timecode_low, flags], data].concat()
}

pub(crate) fn block(track: u8, timecode: i16, flags: u8, data: &[u8]) -> Vec<u8> {
    element(SIMPLE_BLOCK, &block_payload(track, timecode, flags, data))
}

pub(crate) fn block_group(track: u8, timecode: i16, data: &[u8], others: &[Vec<u8>]) -> Vec<u8> {
    let block = element(BLOCK, &block_payload(track, timecode, 0, data));
    element(BLOCK_GROUP, &[block, others.concat()].concat())
}

pub(crate) fn simple_tag(name: &[u8], value: &[u8]) -> Vec<u8> {
    element(
        SIMPLE_TAG,
        &[element(TAG_NAME, name), element(TAG_STRING, value)].concat(),
    )
}

/// Two clusters of three frames.
pub(crate) fn video_recording() -> Recording {
    Recording::new(
        &[video_track(1, &[])],
        vec![
            cluster(
                0,
                &[
                    block(1, 0, KEYFRAME, b"first"),
                    block(1, 33, DELTA, b"second"),
                    block(1, 67, DELTA, b"third"),
                ],
            ),
            cluster(
                100,
                &[
                    block(1, 0, KEYFRAME, b"fourth"),
                    block(1, 33, DELTA, b"fifth"),
                    block(1, 67, DELTA, b"sixth"),
                ],
            ),
        ],
    )
}

/// Video and audio, like what a browser records.
pub(crate) fn audio_video_recording() -> Recording {
    Recording::new(
        &[audio_track(1), video_track(2, &[])],
        vec![
            cluster(
                0,
                &[
                    block(1, 0, KEYFRAME, b"audio 0"),
                    block(2, 5, KEYFRAME, b"video 5"),
                    block(1, 20, KEYFRAME, b"audio 20"),
                    block(1, 40, KEYFRAME, b"audio 40"),
                    block(2, 45, DELTA, b"video 45"),
                ],
            ),
            cluster(
                60,
                &[
                    block(1, 0, KEYFRAME, b"audio 60"),
                    block(1, 20, KEYFRAME, b"audio 80"),
                    block(2, 25, KEYFRAME, b"video 85"),
                    block_group(
                        1,
                        40,
                        b"audio 100",
                        &[element(DISCARD_PADDING, &13_500_000i32.to_be_bytes())],
                    ),
                ],
            ),
        ],
    )
}

/// Recording that has the elements of WebM that libxmf ignores.
pub(crate) fn detailed_recording() -> Recording {
    let master = |id: u32, children: &[Vec<u8>]| element(id, &children.concat());
    let settings = [
        uint(ebml::FLAG_INTERLACED, 2),
        uint(ebml::ASPECT_RATIO_TYPE, 1),
        uint(ebml::ALPHA_MODE, 1),
    ];
    let size = [uint(PIXEL_WIDTH, 640), uint(PIXEL_HEIGHT, 480)];
    let video = [
        uint(ebml::FLAG_ENABLED, 0),
        uint(ebml::FLAG_LACING, 0),
        element(ebml::CODEC_NAME, b"VP8 of a test"),
        uint(ebml::MAX_BLOCK_ADDITION_ID, 4),
        master(
            ebml::BLOCK_ADDITION_MAPPING,
            &[
                uint(ebml::BLOCK_ADD_ID_VALUE, 4),
                element(ebml::BLOCK_ADD_ID_NAME, b"HDR10+"),
                uint(ebml::BLOCK_ADD_ID_TYPE, 4),
                element(ebml::BLOCK_ADD_ID_EXTRA_DATA, &[1, 2, 3]),
            ],
        ),
        master(VIDEO, &[size.concat(), settings.concat()]),
    ];
    let addition = |id: Option<u64>, data: &[u8]| {
        let id = id.map(|id| uint(ebml::BLOCK_ADD_ID, id)).unwrap_or_default();
        master(ebml::BLOCK_MORE, &[id, element(ebml::BLOCK_ADDITIONAL, data)])
    };
    let additions = |children: &[Vec<u8>]| master(ebml::BLOCK_ADDITIONS, children);
    let clusters = vec![
        cluster(
            0,
            &[
                // Without an ID, this is the first kind of data.
                block_group(1, 0, b"first", &[additions(&[addition(None, b"alpha 0")])]),
                block_group(
                    1,
                    40,
                    b"second",
                    &[
                        additions(&[addition(Some(1), b"alpha 40"), addition(Some(4), b"light")]),
                        element(REFERENCE_BLOCK, &(-40i64).to_be_bytes()),
                    ],
                ),
            ],
        ),
        [
            uint(TIMECODE, 100),
            uint(ebml::PREV_SIZE, 1),
            block(1, 0, KEYFRAME, b"third"),
            block(1, 40, KEYFRAME, b"fourth"),
        ]
        .concat(),
    ];
    let mut recording = Recording::new(&[track(1, 1, b"V_VP8", &video.concat())], clusters);
    let chapter = [
        uint(ebml::CHAPTER_TIME_START, 0),
        element(ebml::CHAPTER_STRING_UID, b"intro"),
        master(
            ebml::CHAPTER_DISPLAY,
            &[
                element(ebml::CHAP_STRING, b"Start"),
                element(ebml::CHAP_COUNTRY, b"ca"),
                element(ebml::CHAP_COUNTRY, b"us"),
            ],
        ),
    ];
    let chapters = master(
        ebml::CHAPTERS,
        &[master(ebml::EDITION_ENTRY, &[master(ebml::CHAPTER_ATOM, &chapter)])],
    );
    let binary = [element(TAG_NAME, b"PICTURE"), element(ebml::TAG_BINARY, &[0, 255, 0])];
    let translated = [
        element(TAG_NAME, b"TITLE"),
        uint(ebml::TAG_DEFAULT, 0),
        element(TAG_STRING, b"Titre"),
    ];
    let targets = master(ebml::TARGETS, &[element(ebml::TARGET_TYPE, b"MOVIE")]);
    let tag = [targets, master(SIMPLE_TAG, &binary), master(SIMPLE_TAG, &translated)];
    recording.trailer = [chapters, master(TAGS, &[master(TAG, &tag)])].concat();

    // The cue is for the second block of the second cluster.
    let cues = |cluster: u64, block: u64| {
        let position = [
            uint(ebml::CUE_TRACK, 1),
            uint(ebml::CUE_CLUSTER_POSITION, cluster),
            uint(ebml::CUE_RELATIVE_POSITION, block),
            uint(ebml::CUE_DURATION, 40),
        ];
        let point = [uint(ebml::CUE_TIME, 140), master(ebml::CUE_TRACK_POSITIONS, &position)];
        master(ebml::CUES, &[master(ebml::CUE_POINT, &point)])
    };
    recording.tags = cues(0, 0);
    let file = ebml::File::read(recording.encode());
    let last = &file.all(&[CLUSTER])[1];
    let position = (last.children[3].offset - last.payload.start) as u64;
    recording.tags = cues(file.cluster_positions()[1], position);
    recording
}

/// Recordings that libwebm and this crate must both accept, or both reject.
pub(crate) fn comparable_recordings() -> Vec<(&'static str, Vec<u8>)> {
    let colour = element(
        COLOUR,
        &[
            uint(MATRIX_COEFFICIENTS, 1),
            uint(RANGE, 2),
            uint(TRANSFER_CHARACTERISTICS, 13),
            uint(PRIMARIES, 1),
        ]
        .concat(),
    );
    let projection = element(
        PROJECTION,
        &[
            uint(PROJECTION_TYPE, 1),
            element(PROJECTION_PRIVATE, &[0, 0, 0, 0, 1, 2, 3, 4]),
            element(PROJECTION_POSE_YAW, &12.5f32.to_be_bytes()),
        ]
        .concat(),
    );
    let one_cluster = |blocks: &[Vec<u8>]| Recording::new(&[video_track(1, &[])], vec![cluster(0, blocks)]);
    let with_track = |settings: &[u8]| Recording {
        tracks: element(TRACKS, &video_track(1, settings)),
        ..video_recording()
    };
    let laced = |lacing: u8, data: &[u8]| {
        one_cluster(&[
            block(1, 0, KEYFRAME, b"first"),
            block(1, 10, lacing, data),
            block(1, 20, DELTA, b"last"),
        ])
    };
    let with_info = |info: &[Vec<u8>]| Recording {
        info: element(INFO, &info.concat()),
        ..video_recording()
    };
    let mut damaged = video_recording();
    damaged.clusters[0].extend([0xA3, 0x85, 0x81]);
    let mut damaged_live = damaged.clone();
    damaged_live.is_live = true;

    let recordings = vec![
        ("video", video_recording()),
        ("live video", video_recording().live()),
        ("audio and video", audio_video_recording()),
        ("live audio and video", audio_video_recording().live()),
        (
            "audio only",
            Recording::new(
                &[audio_track(1)],
                vec![cluster(0, &[block(1, 0, KEYFRAME, b"a"), block(1, 20, KEYFRAME, b"b")])],
            ),
        ),
        ("damaged cluster", damaged),
        ("damaged live cluster", damaged_live),
        ("timecode cut by the end of the file", {
            let mut recording = video_recording().live();
            recording.clusters.push(raw_element(TIMECODE, &[0x88], &[0, 0]));
            recording
        }),
        ("damaged timecode at the end of the file", {
            let mut recording = video_recording().live();
            recording.clusters.push(raw_element(TIMECODE, &[0x7F, 0x00], &[0; 100]));
            recording
        }),
        ("single frame at zero", one_cluster(&[block(1, 0, KEYFRAME, b"only")])),
        ("no cluster", Recording::new(&[video_track(1, &[])], Vec::new())),
        ("empty cluster", one_cluster(&[])),
        (
            "empty cluster before another",
            Recording::new(
                &[video_track(1, &[])],
                vec![cluster(0, &[]), cluster(5, &[block(1, 0, KEYFRAME, b"only")])],
            ),
        ),
        (
            "void elements in a cluster",
            one_cluster(&[
                element(VOID, &[0; 5]),
                block(1, 0, KEYFRAME, b"first"),
                element(VOID, &[]),
                block(1, 7, DELTA, b"last"),
            ]),
        ),
        (
            "first block is a delta frame",
            one_cluster(&[block(1, 9, DELTA, b"only")]),
        ),
        (
            "negative relative timecode",
            Recording::new(
                &[video_track(1, &[])],
                vec![cluster(
                    50,
                    &[block(1, -50, KEYFRAME, b"first"), block(1, 0, DELTA, b"last")],
                )],
            ),
        ),
        (
            "timestamps that go backward",
            one_cluster(&[block(1, 9, KEYFRAME, b"first"), block(1, 8, DELTA, b"last")]),
        ),
        (
            "distant frames",
            Recording::new(
                &[video_track(1, &[])],
                vec![
                    cluster(0, &[block(1, 0, KEYFRAME, b"a"), block(1, 29_999, DELTA, b"b")]),
                    cluster(30_000, &[block(1, 0, DELTA, b"c")]),
                    cluster(100_000, &[block(1, 0, DELTA, b"d"), block(1, 30_001, DELTA, b"e")]),
                ],
            ),
        ),
        (
            "distant audio frames",
            Recording::new(
                &[audio_track(1), video_track(2, &[])],
                vec![
                    cluster(0, &[block(1, 0, KEYFRAME, b"a"), block(2, 0, KEYFRAME, b"v")]),
                    cluster(20_000, &[block(1, 0, KEYFRAME, b"b"), block(1, 10_000, KEYFRAME, b"c")]),
                    cluster(40_000, &[block(1, 0, KEYFRAME, b"d"), block(2, 5, DELTA, b"w")]),
                ],
            ),
        ),
        (
            "two videos",
            Recording::new(
                &[video_track(1, &[]), video_track(2, &[])],
                vec![
                    cluster(0, &[block(1, 0, KEYFRAME, b"a"), block(2, 20, KEYFRAME, b"b")]),
                    cluster(1000, &[block(1, 0, KEYFRAME, b"a"), block(2, 20, DELTA, b"b")]),
                    cluster(1500, &[block(1, 0, DELTA, b"a"), block(2, 20, KEYFRAME, b"b")]),
                    cluster(31500, &[block(1, 0, DELTA, b"a"), block(2, 20, DELTA, b"b")]),
                    cluster(62000, &[block(1, 0, DELTA, b"a"), block(2, 20, DELTA, b"b")]),
                ],
            ),
        ),
        // The audio is not marked as keyframes.
        (
            "two videos and audio",
            Recording::new(
                &[video_track(1, &[]), video_track(2, &[]), audio_track(3)],
                vec![
                    cluster(
                        0,
                        &[
                            block(1, 0, KEYFRAME, b"a"),
                            block(2, 20, KEYFRAME, b"b"),
                            block(3, 30, DELTA, b"s"),
                        ],
                    ),
                    cluster(
                        1000,
                        &[
                            block(1, 0, KEYFRAME, b"a"),
                            block(2, 20, DELTA, b"b"),
                            block(3, 30, DELTA, b"s"),
                        ],
                    ),
                    cluster(
                        1500,
                        &[
                            block(1, 0, DELTA, b"a"),
                            block(2, 20, KEYFRAME, b"b"),
                            block(3, 30, DELTA, b"s"),
                        ],
                    ),
                    cluster(
                        31500,
                        &[
                            block(1, 0, DELTA, b"a"),
                            block(2, 20, DELTA, b"b"),
                            block(3, 30, DELTA, b"s"),
                        ],
                    ),
                    cluster(
                        62000,
                        &[
                            block(1, 0, DELTA, b"a"),
                            block(2, 20, DELTA, b"b"),
                            block(3, 30, DELTA, b"s"),
                        ],
                    ),
                ],
            ),
        ),
        (
            "block groups",
            one_cluster(&[
                block_group(1, 0, b"key", &[]),
                block_group(1, 10, b"delta", &[element(REFERENCE_BLOCK, &(-10i16).to_be_bytes())]),
                block_group(
                    1,
                    20,
                    b"padded",
                    &[
                        element(REFERENCE_BLOCK, &(-10i16).to_be_bytes()),
                        element(DISCARD_PADDING, &(-300i16).to_be_bytes()),
                    ],
                ),
            ]),
        ),
        ("unknown track", one_cluster(&[block(3, 0, KEYFRAME, b"first")])),
        (
            "empty second block",
            one_cluster(&[block(1, 0, KEYFRAME, b"first"), block(1, 1, DELTA, b"")]),
        ),
        ("Xiph lacing", laced(0x02, b"\x02\x01\x02abbccc")),
        ("fixed lacing", laced(0x04, b"\x02aabbcc")),
        ("uneven fixed lacing", laced(0x04, b"\x02aabbc")),
        ("EBML lacing", laced(0x06, b"\x02\x82\xC0aabbbccc")),
        ("EBML lacing of one frame", laced(0x06, b"\x00\x82aa")),
        ("too long lacing", laced(0x06, b"\x01\x89aa")),
        ("colour", with_track(&colour)),
        (
            "colour with unsupported primaries",
            with_track(&element(COLOUR, &uint(PRIMARIES, 12))),
        ),
        (
            "colour with an unknown element",
            with_track(&element(COLOUR, &uint(VOID, 0))),
        ),
        ("projection", with_track(&projection)),
        (
            "display size and stereo mode",
            with_track(
                &[
                    uint(DISPLAY_WIDTH, 1280),
                    uint(DISPLAY_HEIGHT, 480),
                    uint(STEREO_MODE, 1),
                ]
                .concat(),
            ),
        ),
        (
            "tags",
            video_recording().with_tags(&[
                element(
                    TAG,
                    &[simple_tag(b"TITLE", b"session"), simple_tag(b"ARTIST", b"someone")].concat(),
                ),
                element(TAG, &simple_tag(b"COMMENT", "\u{e9}t\u{e9}".as_bytes())),
            ]),
        ),
        (
            "tag without content",
            video_recording().with_tags(&[element(TAG, &uint(VOID, 0))]),
        ),
        (
            "several video tracks",
            Recording::new(
                &[video_track(1, &[]), video_track(4, &colour)],
                vec![cluster(
                    0,
                    &[
                        block(1, 0, KEYFRAME, b"a"),
                        block(4, 1, KEYFRAME, b"b"),
                        block(1, 2, DELTA, b"c"),
                    ],
                )],
            ),
        ),
        (
            "subtitles",
            Recording::new(
                &[track(1, 17, b"S_TEXT/UTF8", &[]), video_track(2, &[])],
                vec![cluster(
                    0,
                    &[block(1, 0, KEYFRAME, b"text"), block(2, 5, KEYFRAME, b"video")],
                )],
            ),
        ),
        (
            "other codec",
            Recording {
                tracks: element(
                    TRACKS,
                    &track(
                        1,
                        1,
                        b"V_MPEG4/ISO/AVC",
                        &element(VIDEO, &[uint(PIXEL_WIDTH, 16), uint(PIXEL_HEIGHT, 16)].concat()),
                    ),
                ),
                ..video_recording()
            },
        ),
        (
            "VP9",
            Recording {
                tracks: element(
                    TRACKS,
                    &track(
                        1,
                        1,
                        b"V_VP9",
                        &element(VIDEO, &[uint(PIXEL_WIDTH, 16), uint(PIXEL_HEIGHT, 16)].concat()),
                    ),
                ),
                ..video_recording()
            },
        ),
        (
            "duration",
            with_info(&[uint(TIMECODE_SCALE, 1_000_000), float(DURATION, 1_234.567_890_1)]),
        ),
        (
            "other timecode scale",
            with_info(&[uint(TIMECODE_SCALE, 333_333), float(DURATION, 501.123_456)]),
        ),
        ("default timecode scale", with_info(&[])),
        ("elements that are ignored", detailed_recording()),
    ];
    recordings
        .into_iter()
        .map(|(name, recording)| (name, recording.encode()))
        .collect()
}

/// Directory that is removed at the end of a test.
#[derive(Debug)]
pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(name: &str) -> Self {
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("xmf-webm-{name}-{}", process::id()));
        fs::create_dir_all(&path).expect("create the temporary directory");
        Self(path)
    }

    pub(crate) fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // A leftover directory in the target directory is harmless.
        let _ = fs::remove_dir_all(&self.0);
    }
}
