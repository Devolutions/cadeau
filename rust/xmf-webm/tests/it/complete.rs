//! Tests of the copies of Matroska files that keep all their tracks and settings.

use std::fs;
use std::io::Cursor;

use xmf_webm::{
    convert_to_webm, cut, cut_file_with, join, shorten, split, CodecId, Dimensions, FileOptions, Frame, Muxer,
    OtherElement, Packet, ParseError, ProblemKind, Reader, Recording, Recovery, RemuxError, RemuxOptions,
    SegmentHeader, SplitLimits, StereoMode, Track, TrackEncoding, TrackPurpose, TrackSettings, UnsupportedTracks,
};

use crate::ebml::{
    element, uint, File, AUDIO, BLOCK_DURATION, BLOCK_GROUP, CLUSTER, CODEC_PRIVATE, COLOUR, CONTENT_COMPRESSION,
    CONTENT_COMP_ALGO, CONTENT_ENCODING, CONTENT_ENCODINGS, DEFAULT_DURATION, MATRIX_COEFFICIENTS, PIXEL_HEIGHT,
    PIXEL_WIDTH, RANGE, STEREO_MODE, TIMECODE, TRACKS, TRACK_ENTRY, VIDEO,
};
use crate::files::{
    block, block_group, cluster, detailed_recording, track, Recording as Input, TempDir, DELTA, KEYFRAME,
};

const FLAG_HEARING_IMPAIRED: u32 = 0x55AB;
const FLAG_ORIGINAL: u32 = 0x55AE;
const FLAG_COMMENTARY: u32 = 0x55AF;
const FIELD_ORDER: u32 = 0x9D;
const ATTACHMENT_LINK: u32 = 0x7446;
const EMPHASIS: u32 = 0x52F1;
const UNCOMPRESSED_FOUR_CC: u32 = 0x2E_B524;
/// Of a colour, but unknown.
const UNKNOWN: u32 = 0x55BF;

const TEXT: u64 = 0x11;
const BUTTONS: u64 = 0x12;

/// Fixed-size lacing.
const LACES: u8 = 0x84;

const MS: u64 = 1_000_000;

fn zlib() -> Vec<u8> {
    let compression = element(CONTENT_COMPRESSION, &uint(CONTENT_COMP_ALGO, 0));
    element(CONTENT_ENCODINGS, &element(CONTENT_ENCODING, &compression))
}

/// Pictures every 100 ms with a key frame each second, sound every 50 ms, four at a time, and other tracks.
fn film() -> Input {
    let video = [
        uint(PIXEL_WIDTH, 64),
        uint(PIXEL_HEIGHT, 48),
        uint(STEREO_MODE, 13),
        uint(FIELD_ORDER, 6),
        element(UNCOMPRESSED_FOUR_CC, b"I420"),
        element(COLOUR, &[uint(MATRIX_COEFFICIENTS, 9), uint(UNKNOWN, 1)].concat()),
    ];
    let video = [
        element(VIDEO, &video.concat()),
        uint(ATTACHMENT_LINK, 77),
        uint(FLAG_ORIGINAL, 1),
    ];
    let sound = [
        element(AUDIO, &uint(EMPHASIS, 1)),
        uint(DEFAULT_DURATION, 50 * MS),
        uint(FLAG_COMMENTARY, 0),
    ];
    let tracks = [
        track(1, 1, b"V_MPEG4/ISO/AVC", &video.concat()),
        track(2, 2, b"A_AAC", &sound.concat()),
        track(
            3,
            TEXT,
            b"S_TEXT/ASS",
            &[element(CODEC_PRIVATE, b"[styles]"), uint(FLAG_HEARING_IMPAIRED, 1)].concat(),
        ),
        track(4, TEXT, b"S_HDMV/PGS", &zlib()),
        track(5, TEXT, b"S_TEXT/WEBVTT", &element(CODEC_PRIVATE, b"WEBVTT")),
        track(6, BUTTONS, b"B_VOBBTN", b""),
    ];
    let clusters = (0u8..4).map(|second| {
        let mut blocks = Vec::new();
        for tenth in 0u8..10 {
            let time = i16::from(tenth) * 100;
            let flags = if tenth == 0 { KEYFRAME } else { DELTA };
            blocks.push(block(1, time, flags, &[second, tenth]));
            if tenth % 2 == 0 {
                let first = tenth * 2;
                blocks.push(block(2, time, LACES, &[3, first, first + 1, first + 2, first + 3]));
            }
            if tenth == 3 {
                let text = |track, data: &[u8]| block_group(track, time, data, &[uint(BLOCK_DURATION, 900)]);
                blocks.push(text(3, &[b'a', second]));
                blocks.push(text(5, &[b'w', second]));
                // It is not really compressed, which nothing here looks at.
                blocks.push(block(4, time, KEYFRAME, &[0x78, second]));
                blocks.push(block(6, time, KEYFRAME, &[b'b', second]));
            }
        }
        cluster(u64::from(second) * 1000, &blocks)
    });
    Input::new(&tracks, clusters.collect())
}

fn open(file: &[u8]) -> Reader<Cursor<&[u8]>> {
    Reader::new_complete(Cursor::new(file)).expect("the file is valid")
}

fn output() -> Cursor<Vec<u8>> {
    Cursor::new(Vec::new())
}

/// Track, time and duration in milliseconds, and data, in the order of the tracks. Blocks with frames that cannot be read are left
/// out.
fn frames(file: &[u8]) -> Vec<(u8, u64, Option<u64>, Vec<u8>)> {
    let mut reader = open(file);
    let mut frames = Vec::new();
    loop {
        match reader.next_frame() {
            Ok(Some(packet)) => frames.push((
                packet.frame.track.get(),
                packet.frame.timestamp_ns / MS,
                packet.duration_ns.map(|duration| duration / MS),
                packet.frame.data.to_vec(),
            )),
            Ok(None) => break,
            Err(ParseError::Encoded { encoding, .. }) => assert_eq!(encoding, TrackEncoding::Compressed),
            Err(error) => panic!("{error}"),
        }
    }
    frames.sort();
    frames
}

/// Blocks of a track as they are in the file, with their time in milliseconds.
fn blocks(file: &[u8], track: u8) -> Vec<(u64, Vec<u8>)> {
    let file = File::read(file.to_vec());
    let mut blocks = Vec::new();
    let mut start = 0;
    for element in file.all(&[CLUSTER]).iter().flat_map(|cluster| &cluster.children) {
        let block = match element.id {
            TIMECODE => {
                start = file.uint(element);
                continue;
            }
            BLOCK_GROUP => &element.children[0],
            _ => element,
        };
        if let [number, high, low, _, data @ ..] = file.payload(block) {
            if *number == 0x80 | track {
                let time = i64::from(i16::from_be_bytes([*high, *low]));
                blocks.push((start.wrapping_add_signed(time), data.to_vec()));
            }
        }
    }
    blocks
}

fn remux(file: &[u8], change: impl FnOnce(&mut RemuxOptions)) -> Vec<u8> {
    let mut options = RemuxOptions::default();
    change(&mut options);
    let recording = Recording::parse_with(Cursor::new(file), options).expect("the file is valid");
    recording.remux(output()).expect("the copy is made").into_inner()
}

fn is_matroska(file: &[u8]) -> bool {
    open(file).is_matroska()
}

fn check_tracks(tracks: &[Track]) {
    let codecs: Vec<_> = tracks.iter().map(|track| track.codec_id.as_bytes().to_vec()).collect();
    let expected: [&[u8]; 6] = [
        b"V_MPEG4/ISO/AVC",
        b"A_AAC",
        b"S_TEXT/ASS",
        b"S_HDMV/PGS",
        b"S_TEXT/WEBVTT",
        b"B_VOBBTN",
    ];
    assert_eq!(codecs, expected);
    let other = |id, data: &[u8]| OtherElement {
        id,
        data: data.to_vec(),
    };

    let TrackSettings::Video(video) = &tracks[0].settings else {
        panic!("this is a video");
    };
    assert_eq!(video.stereo_mode, StereoMode::Other(13));
    assert_eq!(video.field_order, Some(6));
    assert_eq!(video.other_elements, [other(UNCOMPRESSED_FOUR_CC, b"I420")]);
    assert_eq!(
        video.colour.as_ref().and_then(|colour| colour.matrix_coefficients),
        Some(9)
    );
    assert_eq!(tracks[0].other_elements, [other(ATTACHMENT_LINK, &77u64.to_be_bytes())]);
    assert_eq!(tracks[0].purpose.original, Some(true));
    assert_eq!(tracks[0].purpose.commentary, None);

    let TrackSettings::Audio(sound) = &tracks[1].settings else {
        panic!("this is sound");
    };
    assert_eq!(sound.other_elements, [other(EMPHASIS, &1u64.to_be_bytes())]);
    assert_eq!(tracks[1].purpose.commentary, Some(false));

    assert_eq!(tracks[2].settings, TrackSettings::Text);
    assert_eq!(tracks[2].codec_private.as_deref(), Some(&b"[styles]"[..]));
    assert_eq!(tracks[2].purpose.hearing_impaired, Some(true));
    assert_eq!(tracks[3].other_elements[0].id, CONTENT_ENCODINGS);
    assert_eq!(tracks[4].codec_private.as_deref(), Some(&b"WEBVTT"[..]));
    assert_eq!(tracks[5].settings, TrackSettings::Other(BUTTONS));
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn copies_keep_all_the_tracks() {
    let file = film().encode_as("matroska");
    check_tracks(&open(&file).header().tracks);
    let expected = frames(&file);
    let count = |track| expected.iter().filter(|frame| frame.0 == track).count();
    assert_eq!([1, 2, 3, 4, 5, 6].map(count), [40, 80, 4, 0, 4, 4]);

    let mut recovery = Recovery::new_complete(Cursor::new(&file)).expect("the file is valid");
    let (repaired, problems) = recovery.repair(output()).expect("the copy is made");
    assert!(
        problems.iter().all(|problem| problem.kind == ProblemKind::NoIndex),
        "{problems:?}"
    );
    let (whole, _) = cut(&mut open(&file), 0, None, output()).expect("the copy is made");
    let copies = [
        remux(&file, |options| options.keep_matroska = true),
        remux(&file, |options| {
            options.keep_matroska = true;
            options.cues_first = true;
        }),
        repaired.into_inner(),
        whole.into_inner(),
    ];
    for copy in copies {
        assert!(is_matroska(&copy));
        check_tracks(&open(&copy).header().tracks);
        assert!(frames(&copy) == expected);
        assert_eq!(blocks(&copy, 4), blocks(&file, 4), "compressed frames");
        // The copy of a copy is the same.
        let again = remux(&copy, |options| options.keep_matroska = true);
        let tracks = |file: &[u8]| File::read(file.to_vec()).payloads(&[TRACKS])[0].to_vec();
        assert_eq!(tracks(&again), tracks(&copy));
    }
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn a_cut_starts_with_the_subtitles_that_are_shown() {
    let file = film().encode_as("matroska");
    let times = |copy: &[u8], track| -> Vec<_> {
        blocks(copy, track)
            .iter()
            .map(|(time, data)| (*time, data[1]))
            .collect()
    };
    let (copy, part) = cut(&mut open(&file), 2_100 * MS, Some(3_500 * MS), output()).expect("the copy is made");
    let copy = copy.into_inner();
    assert_eq!((part.start_ns, part.end_ns), (2_000 * MS, 3_500 * MS));
    // Those without a duration last until the next one.
    for track in [3, 4, 5, 6] {
        assert_eq!(times(&copy, track), [(0, 1), (300, 2), (1_300, 3)], "track {track}");
    }
    let durations = |copy: &[u8], track| -> Vec<_> {
        let frames = frames(copy).into_iter().filter(|frame| frame.0 == track);
        frames.map(|frame| frame.2).collect()
    };
    assert_eq!(durations(&copy, 3), [Some(200), Some(900), Some(200)]);
    assert_eq!(durations(&copy, 6), [None; 3]);

    // One is shown before the second part, and it is far before the last one.
    let limits = SplitLimits {
        max_duration_ns: Some(1_000 * MS),
        ..SplitLimits::default()
    };
    let mut input = film();
    let still: Vec<_> = (4..60)
        .map(|second| cluster(second * 1000, &[block(1, 0, KEYFRAME, &[9, 9])]))
        .collect();
    input.clusters.extend(still);
    let long = input.encode_as("matroska");
    let mut parts = Vec::new();
    let mut readers = open(&long);
    let mut files = Vec::new();
    let (mut count, parts_dir) = (0, TempDir::new("complete-split"));
    split(&mut readers, limits, |number| {
        count = number;
        let path = parts_dir.join(&format!("{number}.mkv"));
        files.push(path.clone());
        fs::File::create(path).map_err(RemuxError::Open)
    })
    .expect("the parts are made");
    for path in files {
        parts.push(fs::read(path).expect("the part is there"));
    }
    assert_eq!((parts.len(), count), (59, 59));
    assert_eq!(times(&parts[1], 4), [(0, 0), (300, 1)]);
    assert_eq!(times(&parts[58], 4), [(0, 3)]);
    assert_eq!(times(&parts[58], 3), []);
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn only_tracks_with_the_same_settings_are_joined() {
    let file = film().encode_as("matroska");
    let mut other = film();
    let position = |tracks: &[u8]| tracks.windows(8).position(|bytes| bytes == b"[styles]");
    let start = position(&other.tracks).expect("the settings are there");
    other.tracks[start..start + 8].copy_from_slice(b"[others]");
    let other = other.encode_as("matroska");

    let (same, _) = join(&mut [open(&file), open(&file)], output()).expect("the files can be joined");
    let same = same.into_inner();
    check_tracks(&open(&same).header().tracks);
    assert_eq!(blocks(&same, 4).len(), 8);
    assert_eq!(blocks(&same, 6).len(), 8);

    let (joined, _) = join(&mut [open(&file), open(&other)], output()).expect("the files can be joined");
    let joined = joined.into_inner();
    let reader = open(&joined);
    let tracks = &reader.header().tracks;
    assert_eq!(tracks.len(), 7);
    assert_eq!(tracks[6].codec_private.as_deref(), Some(&b"[others]"[..]));
    assert_eq!((blocks(&joined, 3).len(), blocks(&joined, 7).len()), (4, 4));

    // The sound cannot be compressed in only one of them.
    let mut compressed = film();
    compressed.tracks = element(
        TRACKS,
        &[
            track(
                1,
                1,
                b"V_MPEG4/ISO/AVC",
                &element(VIDEO, &[uint(PIXEL_WIDTH, 64), uint(PIXEL_HEIGHT, 48)].concat()),
            ),
            track(2, 2, b"A_AAC", &[element(AUDIO, b""), zlib()].concat()),
        ]
        .concat(),
    );
    let compressed = compressed.encode_as("matroska");
    let error = join(&mut [open(&file), open(&compressed)], output()).expect_err("they are too different");
    assert!(matches!(error.error, RemuxError::Mismatch(_)), "{error:?}");
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn a_shorter_copy_keeps_compressed_subtitles() {
    let file = film().encode_as("matroska");
    let is_active = |_: &Track, _: Packet<'_>| false;
    let (copy, removed) = shorten(&mut open(&file), output(), 100 * MS, is_active).expect("the copy is made");
    let copy = copy.into_inner();
    assert!(!removed.is_empty());
    check_tracks(&open(&copy).header().tracks);
    for track in 3..=6 {
        let data = |file: &[u8]| -> Vec<_> { blocks(file, track).into_iter().map(|(_, data)| data).collect() };
        assert_eq!(data(&copy), data(&file), "track {track}");
    }
}

#[test]
fn webm_files_are_copied_as_before() {
    let file = detailed_recording().encode();
    let complete = open(&file);
    let normal = Reader::new(Cursor::new(&file[..])).expect("the file is valid");
    assert_eq!(complete.header(), normal.header());
    // An ID is random when the file has none.
    let copy = |change: fn(&mut RemuxOptions)| {
        let mut options = RemuxOptions::default();
        change(&mut options);
        let mut recording = Recording::parse_with(Cursor::new(&file), options).expect("the file is valid");
        let header = recording.header_mut();
        let tracks = header.tracks.iter_mut().map(|track| &mut track.uid);
        let chapters = header.chapters.iter_mut().map(|chapter| &mut chapter.uid);
        for (index, uid) in (1..).zip(tracks.chain(chapters)) {
            *uid = Some(index);
        }
        recording.remux(output()).expect("the copy is made").into_inner()
    };
    assert!(copy(|options| options.keep_matroska = true) == copy(|options| options.keep_all = true));
    let mut recovery = Recovery::new_complete(Cursor::new(&file)).expect("the file is valid");
    let (complete, _) = recovery.repair(output()).expect("the copy is made");
    let mut recovery = Recovery::new(Cursor::new(&file)).expect("the file is valid");
    let (normal, _) = recovery.repair(output()).expect("the copy is made");
    assert_eq!(complete.into_inner().len(), normal.into_inner().len());
}

/// The start of a file tells whether it is a Matroska file. Without it, the codecs do.
#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn a_damaged_start_does_not_change_what_is_kept() {
    let damage = |mut file: Vec<u8>| {
        // Nothing is found from there.
        file[..4].fill(0);
        file
    };
    let repair = |file: Vec<u8>| {
        let mut recovery = Recovery::new_complete(Cursor::new(file)).expect("the tracks are found");
        let (copy, problems) = recovery.repair(output()).expect("the copy is made");
        assert_eq!(problems[0].kind, ProblemKind::DamagedHeader);
        copy.into_inner()
    };
    let copy = repair(damage(film().encode()));
    assert!(is_matroska(&copy));
    assert_eq!(open(&copy).header().tracks.len(), 6);

    // A track of buttons cannot have events, and WebM does not have it.
    let tracks = [
        track(
            1,
            1,
            b"V_VP8",
            &element(VIDEO, &[uint(PIXEL_WIDTH, 64), uint(PIXEL_HEIGHT, 48)].concat()),
        ),
        track(2, BUTTONS, b"D_WEBVTT/METADATA", b""),
    ];
    let blocks = [block(1, 0, KEYFRAME, b"picture"), block(2, 0, KEYFRAME, b"a\n\nevent")];
    let copy = repair(damage(Input::new(&tracks, vec![cluster(0, &blocks)]).encode()));
    assert!(!is_matroska(&copy));
    assert_eq!(open(&copy).header().tracks.len(), 1);
}

#[test]
fn only_matroska_files_get_what_webm_does_not_allow() {
    let mut header = SegmentHeader::new("test");
    let mut video = Track::video(CodecId::Vp8, Dimensions::new(64, 48));
    video.purpose = TrackPurpose::default();
    video.purpose.original = Some(true);
    video.other_elements = vec![OtherElement {
        id: ATTACHMENT_LINK,
        data: vec![7],
    }];
    if let TrackSettings::Video(settings) = &mut video.settings {
        settings.stereo_mode = StereoMode::Other(13);
        settings.field_order = Some(1);
        settings.other_elements = vec![OtherElement {
            id: UNCOMPRESSED_FOUR_CC,
            data: b"I420".to_vec(),
        }];
    }
    let number = header.add_track(video).expect("the track is valid");
    let write = |header: SegmentHeader| {
        let mut muxer = Muxer::new_seekable(output(), header).expect("the header is valid");
        let frame = Frame {
            track: number,
            timestamp_ns: 0,
            is_keyframe: true,
            discard_padding_ns: None,
            data: b"key",
        };
        muxer.write_frame(frame).expect("the frame is valid");
        File::read(muxer.finalize().expect("the file is complete").into_inner())
    };
    let entry = [TRACKS, TRACK_ENTRY];
    let has = |file: &File, path: &[u32]| !file.payloads(&[&entry, path].concat()).is_empty();
    let paths: [&[u32]; 5] = [
        &[ATTACHMENT_LINK],
        &[FLAG_ORIGINAL],
        &[VIDEO, STEREO_MODE],
        &[VIDEO, FIELD_ORDER],
        &[VIDEO, UNCOMPRESSED_FOUR_CC],
    ];
    let webm = write(header.clone());
    assert!(!is_matroska(&webm.bytes));
    assert!(paths.iter().all(|path| !has(&webm, path)));

    header.is_matroska = true;
    let matroska = write(header);
    assert!(is_matroska(&matroska.bytes));
    assert!(paths.iter().all(|path| has(&matroska, path)));
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn a_track_of_subtitles_can_be_written() {
    let mut header = SegmentHeader::new("test");
    let mut subtitles = Track::subtitles("S_TEXT/ASS");
    subtitles.codec_private = Some(b"[styles]".to_vec());
    let track = header.add_track(subtitles).expect("the track is valid");
    let mut muxer = Muxer::new_seekable(output(), header).expect("the header is valid");
    let mut packet = Packet::new(Frame {
        track,
        timestamp_ns: 500 * MS,
        is_keyframe: true,
        discard_padding_ns: None,
        data: b"0,0,Default,,0,0,0,,Hello",
    });
    packet.duration_ns = Some(700 * MS);
    muxer.write_packet(packet).expect("the text is valid");
    let file = muxer.finalize().expect("the file is complete").into_inner();
    assert!(is_matroska(&file));
    assert_eq!(
        frames(&file),
        [(1, 500, Some(700), b"0,0,Default,,0,0,0,,Hello".to_vec())]
    );
    // The usual reader leaves it out.
    let reader = Reader::new(Cursor::new(&file[..])).expect("the file is valid");
    assert!(reader.header().tracks.iter().all(|track| !track.is_text()));

    let mut header = SegmentHeader::new("test");
    let mut wrong = Track::subtitles("S_TEXT/ASS");
    wrong.settings = TrackSettings::Other(0);
    let is_refused = header.add_track(wrong).is_err() || Muxer::new_seekable(output(), header).is_err();
    assert!(is_refused);
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn a_webm_file_can_be_made_from_a_complete_reader() {
    let mut input = film();
    let end = input.tracks.windows(15).position(|bytes| bytes == b"V_MPEG4/ISO/AVC");
    let start = end.expect("the codec is there");
    // The same length, so that the sizes stay right. Zeros at the end of a text are ignored.
    input.tracks[start..start + 15].copy_from_slice(b"V_VP8\0\0\0\0\0\0\0\0\0\0");
    let file = input.encode_as("matroska");
    let (copy, left_out) =
        convert_to_webm(&mut open(&file), output(), UnsupportedTracks::LeaveOut).expect("the copy is made");
    let copy = copy.into_inner();
    assert!(!is_matroska(&copy));
    assert_eq!(left_out.len(), 5);
    let reader = open(&copy);
    let tracks = &reader.header().tracks;
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].purpose, TrackPurpose::default());
    assert_eq!(tracks[0].other_elements, []);
}

#[test]
#[cfg_attr(not(feature = "matroska"), ignore = "needs all of Matroska")]
fn the_name_of_the_output_tells_what_to_keep() {
    for (name, expected) in [
        ("a.mkv", true),
        ("a.MKA", true),
        ("b/a.mks", true),
        ("a.webm", false),
        ("mkv", false),
        ("a.mkv.part", false),
    ] {
        assert_eq!(FileOptions::from_output(name).keep_matroska, expected, "{name}");
    }
    let dir = TempDir::new("complete-cut");
    let (input, output) = (dir.join("in.mkv"), dir.join("out.mkv"));
    // The usual reader refuses a colour with something that it does not know.
    let mut film = film();
    let unknown = uint(UNKNOWN, 1);
    let start = film.tracks.windows(unknown.len()).position(|bytes| bytes == unknown);
    let start = start.expect("the element is there");
    film.tracks[start..start + unknown.len()].copy_from_slice(&uint(RANGE, 1));
    fs::write(&input, film.encode_as("matroska")).expect("the file is written");
    cut_file_with(&input, &output, 0, None, FileOptions::from_output(&output)).expect("the copy is made");
    check_tracks(&open(&fs::read(&output).expect("the copy is there")).header().tracks);
    cut_file_with(&input, &output, 0, None, FileOptions::default()).expect("the copy is made");
    assert_eq!(
        open(&fs::read(&output).expect("the copy is there"))
            .header()
            .tracks
            .len(),
        2
    );
}
