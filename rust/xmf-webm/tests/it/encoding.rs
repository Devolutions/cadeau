//! Tests of tracks that are compressed or encrypted.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::io::Cursor;

use xmf_webm::{
    cut, ParseError, Reader, Recording, RemuxError, RemuxOptions, SegmentHeader, TrackEncoding, ZlibDecoder,
};

use crate::ebml::{
    element, uint, CODEC_PRIVATE, CONTENT_COMPRESSION, CONTENT_COMP_ALGO, CONTENT_COMP_SETTINGS, CONTENT_ENCODING,
    CONTENT_ENCODINGS, CONTENT_ENCODING_ORDER, CONTENT_ENCODING_SCOPE, CONTENT_ENCODING_TYPE, PIXEL_HEIGHT,
    PIXEL_WIDTH, VIDEO,
};
use crate::files::{self, audio_track, block, cluster, track, DELTA, KEYFRAME};

const FRAMES: u64 = 1;
const PRIVATE: u64 = 2;

fn stripping(order: u64, scope: u64, prefix: &[u8]) -> Vec<u8> {
    let compression = [uint(CONTENT_COMP_ALGO, 3), element(CONTENT_COMP_SETTINGS, prefix)].concat();
    let settings = [
        uint(CONTENT_ENCODING_ORDER, order),
        uint(CONTENT_ENCODING_SCOPE, scope),
        element(CONTENT_COMPRESSION, &compression),
    ];
    element(CONTENT_ENCODING, &settings.concat())
}

fn zlib(scope: u64) -> Vec<u8> {
    let settings = [
        uint(CONTENT_ENCODING_SCOPE, scope),
        element(CONTENT_COMPRESSION, &uint(CONTENT_COMP_ALGO, 0)),
    ];
    element(CONTENT_ENCODING, &settings.concat())
}

fn encryption() -> Vec<u8> {
    element(CONTENT_ENCODING, &uint(CONTENT_ENCODING_TYPE, 1))
}

/// File with sound and a video track that has these encodings. The third block has two frames.
fn file(encodings: &[Vec<u8>]) -> Vec<u8> {
    let size = [uint(PIXEL_WIDTH, 640), uint(PIXEL_HEIGHT, 480)].concat();
    let settings = [
        element(VIDEO, &size),
        element(CODEC_PRIVATE, b"private"),
        element(CONTENT_ENCODINGS, &encodings.concat()),
    ];
    let xiph_lacing = 2;
    files::Recording::new(
        &[track(1, 1, b"V_VP8", &settings.concat()), audio_track(2)],
        vec![
            cluster(
                0,
                &[
                    block(1, 0, KEYFRAME, b"first"),
                    block(2, 1, KEYFRAME, b"sound"),
                    block(1, 33, DELTA | xiph_lacing, b"\x01\x03twothree"),
                ],
            ),
            cluster(100, &[block(1, 0, KEYFRAME, b"last"), block(2, 1, KEYFRAME, b"noise")]),
        ],
    )
    .encode()
}

/// Returns the frames, or how those of the video track are stored.
fn read(file: &[u8]) -> Vec<Result<Vec<u8>, TrackEncoding>> {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    let mut frames = Vec::new();
    loop {
        match reader.next_frame() {
            Ok(Some(packet)) => frames.push(Ok(packet.frame.data.to_vec())),
            Ok(None) => return frames,
            Err(ParseError::Encoded { track, encoding }) => {
                assert_eq!(track.get(), 1);
                assert_eq!(reader.track_encoding(track), Some(encoding));
                frames.push(Err(encoding));
            }
            Err(error) => panic!("{error}"),
        }
    }
}

fn header(file: &[u8]) -> SegmentHeader {
    Reader::new(Cursor::new(file)).unwrap().header().clone()
}

fn keep_all() -> RemuxOptions {
    let mut options = RemuxOptions::default();
    options.keep_all = true;
    options
}

#[test]
fn stripped_bytes_are_put_back() {
    let expect = |encodings: &[Vec<u8>], prefix: &str| {
        let file = file(encodings);
        let video = |data: &str| Ok(format!("{prefix}{data}").into_bytes());
        let expected = [
            video("first"),
            Ok(b"sound".to_vec()),
            video("two"),
            video("three"),
            video("last"),
            Ok(b"noise".to_vec()),
        ];
        assert_eq!(read(&file), expected);

        // The copy has complete frames, thus no encoding.
        for options in [RemuxOptions::default(), keep_all()] {
            let recording = Recording::parse_with(Cursor::new(&file), options).unwrap();
            let copy = recording.remux(Cursor::new(Vec::new())).unwrap().into_inner();
            assert_eq!(read(&copy).len(), expected.len());
            assert!(expected.iter().all(|frame| read(&copy).contains(frame)));
        }
        file
    };
    expect(&[], "");
    expect(&[stripping(0, FRAMES, b"abc")], "abc");
    expect(&[stripping(0, FRAMES, b"")], "");
    // The step with the highest order was the last one.
    expect(&[stripping(0, FRAMES, b"1"), stripping(1, FRAMES, b"2")], "12");
    expect(&[stripping(1, FRAMES, b"2"), stripping(0, FRAMES, b"1")], "12");

    let private = |file: &[u8]| header(file).tracks[0].codec_private.clone().unwrap();
    assert_eq!(private(&expect(&[stripping(0, FRAMES, b"a")], "a")), b"private");
    assert_eq!(private(&expect(&[stripping(0, PRIVATE, b"a")], "")), b"aprivate");
    assert_eq!(private(&expect(&[stripping(0, 3, b"a")], "a")), b"aprivate");
}

/// Repeats the data twice, and refuses what begins with `f`.
struct Twice;

impl ZlibDecoder for Twice {
    fn decompress(&self, data: &[u8], max_len: usize) -> Option<Vec<u8>> {
        assert!(max_len >= 1024 * 1024);
        (!data.starts_with(b"f")).then(|| data.repeat(2))
    }
}

/// Returns the encoding of the video, its private data and its frames, which are empty where they are damaged.
type Decompressed = (Option<TrackEncoding>, Option<Vec<u8>>, Vec<Vec<u8>>);

fn decompress(encodings: &[Vec<u8>]) -> Decompressed {
    let mut reader = Reader::new(Cursor::new(file(encodings))).unwrap();
    reader.set_zlib_decoder(Twice);
    let track = reader.header().track_number(0).unwrap();
    let mut frames = Vec::new();
    loop {
        match reader.next_frame() {
            Ok(Some(packet)) if packet.frame.track == track => frames.push(packet.frame.data.to_vec()),
            Ok(Some(packet)) => assert!(packet.frame.data == b"sound" || packet.frame.data == b"noise"),
            Ok(None) => break,
            Err(ParseError::Invalid { .. } | ParseError::Encoded { .. }) => frames.push(Vec::new()),
            Err(error) => panic!("{error}"),
        }
    }
    let private = reader.header().tracks[0].codec_private.clone();
    (reader.track_encoding(track), private, frames)
}

#[test]
fn compressed_frames_need_a_decoder() {
    let frames = |frames: [&str; 4]| frames.map(|frame| frame.as_bytes().to_vec()).to_vec();
    let plain = frames(["first", "two", "three", "last"]);
    // The other frames are read after the one that is damaged.
    let twice = frames(["", "twotwo", "threethree", "lastlast"]);
    let private = |data: &[u8]| Some(data.to_vec());
    assert_eq!(decompress(&[zlib(FRAMES)]), (None, private(b"private"), twice.clone()));
    assert_eq!(
        decompress(&[zlib(PRIVATE)]),
        (None, private(b"privateprivate"), plain.clone())
    );
    assert_eq!(
        decompress(&[zlib(FRAMES | PRIVATE)]),
        (None, private(b"privateprivate"), twice.clone())
    );
    assert_eq!(
        decompress(&[zlib(FRAMES), zlib(PRIVATE)]),
        (None, private(b"privateprivate"), twice)
    );
    assert_eq!(decompress(&[]), (None, private(b"private"), plain));

    // Two steps, and another algorithm.
    let compressed = Some(TrackEncoding::Compressed);
    let bzlib = element(
        CONTENT_ENCODING,
        &element(CONTENT_COMPRESSION, &uint(CONTENT_COMP_ALGO, 1)),
    );
    for encodings in [
        vec![zlib(FRAMES), zlib(FRAMES)],
        vec![stripping(0, FRAMES, b"a"), zlib(FRAMES)],
        vec![stripping(1, FRAMES, b"a"), zlib(FRAMES)],
        vec![stripping(0, FRAMES, b"a"), zlib(PRIVATE)],
        vec![bzlib],
    ] {
        let (encoding, _, frames) = decompress(&encodings);
        assert_eq!(encoding, compressed);
        assert!(frames.iter().all(Vec::is_empty));
    }
}

#[test]
fn damaged_private_data_makes_a_track_unreadable() {
    struct Nothing;
    impl ZlibDecoder for Nothing {
        fn decompress(&self, _: &[u8], _: usize) -> Option<Vec<u8>> {
            None
        }
    }
    let mut reader = Reader::new(Cursor::new(file(&[zlib(PRIVATE)]))).unwrap();
    reader.set_zlib_decoder(Nothing);
    let track = reader.header().track_number(0).unwrap();
    assert_eq!(reader.track_encoding(track), Some(TrackEncoding::Compressed));
    assert_eq!(reader.header().tracks[0].codec_private, None);
    assert!(matches!(reader.next_frame(), Err(ParseError::Encoded { .. })));
}

#[test]
fn compressed_files_are_not_copied_even_with_a_decoder() {
    let mut reader = Reader::new(Cursor::new(file(&[zlib(FRAMES)]))).unwrap();
    reader.set_zlib_decoder(Twice);
    let result = cut(&mut reader, 0, None, Cursor::new(Vec::new()));
    let encoding = TrackEncoding::Compressed;
    assert!(matches!(result, Err(RemuxError::Parse(ParseError::Encoded { encoding: found, .. })) if found == encoding));
}

#[test]
fn frames_that_cannot_be_read_are_errors() {
    let long_prefix = [0; 300];
    let too_many = vec![stripping(0, FRAMES, b"a"); 20];
    for (encodings, encoding) in [
        (vec![zlib(FRAMES)], TrackEncoding::Compressed),
        (vec![zlib(PRIVATE)], TrackEncoding::Compressed),
        (vec![element(CONTENT_ENCODING, &[])], TrackEncoding::Compressed),
        (vec![encryption()], TrackEncoding::Encrypted),
        (vec![stripping(0, FRAMES, b"a"), encryption()], TrackEncoding::Encrypted),
        (vec![stripping(0, FRAMES, &long_prefix)], TrackEncoding::Compressed),
        (too_many, TrackEncoding::Compressed),
        (vec![b"\x62\x40\xFFdamaged".to_vec()], TrackEncoding::Compressed),
    ] {
        let file = file(&encodings);
        let encoded = Err(encoding);
        let (sound, noise) = (Ok(b"sound".to_vec()), Ok(b"noise".to_vec()));
        // The block with two frames gives one error.
        assert_eq!(read(&file), [encoded.clone(), sound, encoded.clone(), encoded, noise]);

        // Without the track, the other ones can be read, and seeking still works.
        let mut reader = Reader::new(Cursor::new(&file)).unwrap();
        let video = reader.header().track_number(0).unwrap();
        reader.set_track_enabled(video, false);
        assert_eq!(reader.next_frame().unwrap().unwrap().frame.data, b"sound");
        assert_eq!(reader.seek(u64::MAX).unwrap(), Some(100_000_000));
        assert_eq!(reader.next_frame().unwrap().unwrap().frame.data, b"noise");
        assert!(reader.next_frame().unwrap().is_none());

        // A copy would not tell how to read them.
        for options in [RemuxOptions::default(), keep_all()] {
            let error = Recording::parse_with(Cursor::new(&file), options).unwrap_err();
            assert!(matches!(error, ParseError::Encoded { .. }), "{error}");
        }
    }
}

/// By default, the frames of all the video tracks go to the last one.
#[test]
fn each_track_has_its_own_stripped_bytes() {
    let size = element(VIDEO, &[uint(PIXEL_WIDTH, 640), uint(PIXEL_HEIGHT, 480)].concat());
    let video_track = |number, prefix: &[u8]| {
        let encodings = element(CONTENT_ENCODINGS, &stripping(0, FRAMES, prefix));
        track(number, 1, b"V_VP8", &[size.clone(), encodings].concat())
    };
    let blocks = [block(1, 0, KEYFRAME, b"first"), block(2, 1, KEYFRAME, b"second")];
    let tracks = [video_track(1, b"1:"), video_track(2, b"2:")];
    let file = files::Recording::new(&tracks, vec![cluster(0, &blocks)]).encode();

    let recording = Recording::parse(Cursor::new(&file)).unwrap();
    let copy = recording.remux(Cursor::new(Vec::new())).unwrap().into_inner();
    let expected = [&b"1:first"[..], b"2:second"].map(|data| Ok(data.to_vec()));
    assert_eq!(read(&copy), expected);
}
