//! Tests of encrypted frames. The real cipher is not in this crate: these tests use a simple one.

#![allow(clippy::unwrap_used)] // A panic is how a test fails.

use std::collections::HashSet;
use std::io::Cursor;
use std::{fs, process};

use xmf_webm::{
    remux_file, remux_file_changed, BlockAddition, CodecId, Dimensions, Encryption, Frame, FrameCipher, MuxError,
    Muxer, Packet, ParseError, Reader, Recording, RemuxError, RemuxOptions, SegmentHeader, TextCue, TextKind, Track,
    TrackEncoding,
};

use crate::corrupted::Random;
use crate::ebml::{
    element, uint, CONTENT_ENCODING, CONTENT_ENCODINGS, CONTENT_ENCODING_TYPE, PIXEL_HEIGHT, PIXEL_WIDTH, VIDEO,
};
use crate::files::{self, block, cluster, track, DELTA, KEYFRAME};

pub(crate) const KEY_ID: &[u8] = b"the id of the key";
pub(crate) const OTHER_ID: &[u8] = b"another id";

/// Stream that depends on the key and on the IV, like AES in counter mode.
pub(crate) struct TestCipher(pub(crate) u64);

impl FrameCipher for TestCipher {
    fn apply(&mut self, iv: [u8; 8], data: &mut [u8]) {
        let mut random = Random(u64::from_be_bytes(iv).wrapping_mul(0x1234_5677) ^ self.0);
        for byte in data {
            *byte ^= random.byte();
        }
    }
}

fn keyframe(text: &str) -> Vec<u8> {
    [b"\x10\0\0\x9D\x01\x2A\x80\x02\xE0\x01", text.as_bytes()].concat()
}

/// Header with a video, sound and events.
pub(crate) fn header(encryption: Option<&Encryption>) -> SegmentHeader {
    let mut header = SegmentHeader::new("test");
    let tracks = [
        Track::video(CodecId::Vp8, Dimensions::new(640, 480)),
        Track::audio(CodecId::Opus, 48_000.0, 2),
        Track::text(TextKind::Metadata),
    ];
    for mut track in tracks {
        track.encryption = encryption.cloned();
        header.add_track(track).unwrap();
    }
    header
}

pub(crate) fn write_all(muxer: &mut Muxer<Cursor<Vec<u8>>>, header: &SegmentHeader) -> Result<(), MuxError> {
    let [video, audio, events] = [0, 1, 2].map(|index| header.track_number(index).unwrap());
    for index in 0..30u64 {
        let timestamp_ns = index * 40_000_000;
        let is_keyframe = index % 10 == 0;
        let picture = if is_keyframe {
            keyframe(&format!("secret picture {index}"))
        } else {
            format!("\x11secret picture {index}").into_bytes()
        };
        let frame = |track, is_keyframe, data| Frame {
            track,
            timestamp_ns,
            is_keyframe,
            discard_padding_ns: None,
            data,
        };
        muxer.write_frame(frame(video, is_keyframe, &picture))?;
        muxer.write_frame(frame(audio, true, format!("secret sound {index:03}").as_bytes()))?;
        if index % 7 == 0 {
            let text = format!("secret event {index}");
            muxer.write_text(events, timestamp_ns, Some(1_000_000), &TextCue::new(&text))?;
        }
    }
    Ok(())
}

fn plain_file() -> Vec<u8> {
    let header = header(None);
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
    write_all(&mut muxer, &header).unwrap();
    muxer.finalize().unwrap().into_inner()
}

pub(crate) fn encrypted_file(key: u64, first_iv: u64) -> Vec<u8> {
    let header = header(Some(&Encryption::new(KEY_ID)));
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
    muxer.set_cipher(TestCipher(key), first_iv).unwrap();
    write_all(&mut muxer, &header).unwrap();
    muxer.finalize().unwrap().into_inner()
}

type Read = (u8, u64, bool, Vec<u8>);

/// Reads all the frames, with a key if there is one.
fn read(file: &[u8], key: Option<u64>) -> Result<Vec<Read>, ParseError> {
    let mut reader = Reader::new(Cursor::new(file)).unwrap();
    if let Some(key) = key {
        for id in [KEY_ID, OTHER_ID] {
            reader.add_cipher(id, TestCipher(key));
        }
    }
    let mut frames = Vec::new();
    while let Some(Packet { frame, .. }) = reader.next_frame()? {
        frames.push((
            frame.track.get(),
            frame.timestamp_ns,
            frame.is_keyframe,
            frame.data.to_vec(),
        ));
    }
    Ok(frames)
}

fn sorted(mut frames: Vec<Read>) -> Vec<Read> {
    frames.sort();
    frames
}

fn contains(file: &[u8], text: &[u8]) -> bool {
    file.windows(text.len()).any(|window| window == text)
}

/// Copies a file and encrypts all its tracks, or decrypts them without a key ID.
pub(crate) fn change_key(file: &[u8], key_id: Option<&[u8]>) -> Vec<u8> {
    let mut recording = Recording::parse_with(Cursor::new(file), keep_all()).unwrap();
    match key_id {
        Some(key_id) => recording.encrypt(Encryption::new(key_id), TestCipher(7), 1 << 40),
        None => recording.add_cipher(KEY_ID, TestCipher(7)),
    }
    recording.remux(Cursor::new(Vec::new())).unwrap().into_inner()
}

/// Reads the frames of an encrypted file as they are stored.
pub(crate) fn stored(file: &[u8]) -> Vec<Vec<u8>> {
    // The parser of the tests does not know about encryption.
    let frames = crate::ebml::File::read(file.to_vec()).frames();
    frames.into_iter().map(|frame| frame.data).collect()
}

fn keep_all() -> RemuxOptions {
    let mut options = RemuxOptions::default();
    options.keep_all = true;
    options
}

#[test]
fn frames_are_encrypted_and_read_back() {
    let plain = plain_file();
    // The second one goes over the largest IV.
    for first_iv in [0x0123_4567_89AB_CDEF, u64::MAX - 5] {
        let file = encrypted_file(7, first_iv);
        assert!(contains(&plain, b"secret") && !contains(&file, b"secret"));
        assert_eq!(read(&file, Some(7)).unwrap(), read(&plain, None).unwrap());

        let stored = stored(&file);
        assert_eq!(stored.len(), 65);
        let mut last = first_iv.wrapping_sub(1);
        for frame in &stored {
            let iv = u64::from_be_bytes(frame[1..9].try_into().unwrap());
            // The IV of a text ends with a line feed.
            let limit = if frame[0] == 3 { 256 } else { 1 };
            assert!((1..=limit).contains(&iv.wrapping_sub(last)), "{last:x} {iv:x}");
            last = iv;
        }
        assert_eq!(stored.iter().filter(|frame| frame[0] == 3).count(), 5);
        let ivs: HashSet<_> = stored.iter().map(|frame| frame[1..9].to_vec()).collect();
        assert_eq!(ivs.len(), stored.len());
    }
}

/// Returns the number of bytes before the text of a cue, as FFmpeg finds it in the bytes of a block. Returns `None` if FFmpeg
/// drops the block, and the rest of the cluster with it.
fn text_offset_in_ffmpeg(block: &[u8]) -> Option<usize> {
    let mut offset = 0;
    for _ in 0..2 {
        offset += block[offset..].iter().position(|byte| b"\r\n".contains(byte))?;
        offset += usize::from(block[offset] == b'\r');
        if block.get(offset) != Some(&b'\n') {
            return None;
        }
        offset += 1;
    }
    Some(offset)
}

/// A program that has no key must find two lines in each text, or it loses the frames after it.
#[test]
fn encrypted_texts_look_like_texts() {
    let first_ivs = [
        0x0123_4567_89AB_CDEF,
        0x0D0D_0D0D_0D0D_0D0D,
        0x0A0D_000D_0D0A_0D0B,
        0x0D0C_FFFF_FFFF_FFF0,
        u64::MAX - 300,
    ];
    let lens = [0, 1, 2, 7, 9, 10, 11, 12, 13, 14, 255, 256, 257, 3_328, 3_338, 65_536];
    let mut events = Track::text(TextKind::Metadata);
    events.encryption = Some(Encryption::new(KEY_ID));
    let mut header = SegmentHeader::new("test");
    let track = header.add_track(events).unwrap();
    let mut count = 0;
    for first_iv in first_ivs {
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
        muxer.set_cipher(TestCipher(7), first_iv).unwrap();
        let mut expected = Vec::new();
        for kind_len in lens {
            for text_len in lens {
                let (kind, text) = ("k".repeat(kind_len), "t".repeat(text_len));
                let cue = TextCue {
                    identifier: &kind,
                    ..TextCue::new(&text)
                };
                muxer
                    .write_text(track, expected.len() as u64 * 1_000_000, Some(1_000_000), &cue)
                    .unwrap();
                expected.push(format!("{kind}\n\n{text}").into_bytes());
            }
        }
        let file = muxer.finalize().unwrap().into_inner();
        let read = read(&file, Some(7)).unwrap();
        assert!(read.into_iter().map(|(.., data)| data).eq(expected));

        let mut ivs = HashSet::new();
        for block in stored(&file) {
            assert!(ivs.insert(block[1..9].to_vec()));
            // Nothing of the text is needed for this, not even its size.
            let offset = text_offset_in_ffmpeg(&block).unwrap();
            assert!(offset <= 10, "{offset}");
            count += 1;
        }
    }
    assert_eq!(count, first_ivs.len() * lens.len() * lens.len());
}

/// A program that has no key takes the flags for the start of an Opus packet, which must then have an even size.
#[test]
fn encrypted_sound_has_an_even_size() {
    let sound: Vec<Vec<u8>> = (0..300usize)
        .map(|len| [vec![31 << 3], vec![9; len]].concat())
        .collect();
    let mut plain_header = SegmentHeader::new("test");
    let track = plain_header
        .add_track(Track::audio(CodecId::Opus, 48_000.0, 1))
        .unwrap();
    let write = |codec: CodecId, codec_private: Option<&[u8]>, is_encrypted: bool| {
        let mut header = plain_header.clone();
        header.tracks[0].codec_id = codec;
        header.tracks[0].codec_private = codec_private.map(<[u8]>::to_vec);
        header.tracks[0].encryption = is_encrypted.then(|| Encryption::new(KEY_ID));
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        if is_encrypted {
            muxer.set_cipher(TestCipher(7), 1).unwrap();
        }
        for (index, data) in sound.iter().enumerate() {
            let frame = Frame {
                track,
                timestamp_ns: index as u64 * 20_000_000,
                is_keyframe: true,
                discard_padding_ns: None,
                data,
            };
            muxer.write_frame(frame).unwrap();
        }
        muxer.finalize().unwrap().into_inner()
    };
    let packets = |file: &[u8], key| -> Vec<Vec<u8>> {
        let frames = read(file, key).unwrap();
        frames.into_iter().map(|(.., data)| data).collect()
    };
    // Padding is only for Opus with a key, and packets with several streams are made in another way.
    let surround = b"OpusHead\x01\x06\x38\x01\x80\xBB\0\0\0\0\x01\x04\x02\0\x04\x01\x02\x03\x05";
    assert_eq!(packets(&write(CodecId::Opus, None, false), None), sound);
    assert_eq!(packets(&write(CodecId::Vorbis, None, true), Some(7)), sound);
    assert_eq!(packets(&write(CodecId::Opus, Some(surround), true), Some(7)), sound);

    let is_right = |file: &[u8]| {
        assert!(stored(file).iter().all(|block| block.len() % 2 == 1));
        for (packet, original) in packets(file, Some(7)).iter().zip(&sound) {
            if original.len() % 2 == 0 {
                assert_eq!(packet, original);
            } else {
                // One frame, and a byte that tells it.
                assert_eq!(*packet, [&[31 << 3 | 3, 1], &original[1..]].concat());
            }
        }
    };
    is_right(&write(CodecId::Opus, None, true));

    // A copy with a key repairs what older versions encrypted.
    let clear = Recording::parse_with(Cursor::new(write(CodecId::Opus, None, false)), keep_all()).unwrap();
    let mut old = write(CodecId::Vorbis, None, true);
    let codec = old.windows(8).position(|bytes| bytes == b"A_VORBIS").unwrap();
    old[codec..][..8].copy_from_slice(b"A_OPUS\0\0");
    assert!(stored(&old).iter().any(|block| block.len() % 2 == 0));
    assert_eq!(packets(&old, Some(7)), sound);
    let mut old = Recording::parse_with(Cursor::new(old), keep_all()).unwrap();
    old.add_cipher(KEY_ID, TestCipher(7));
    for mut recording in [old, clear] {
        recording.encrypt(Encryption::new(KEY_ID), TestCipher(7), 1 << 40);
        is_right(&recording.remux(Cursor::new(Vec::new())).unwrap().into_inner());
    }
}

/// The bytes come from the specification of the elements, and Chromium plays files that have them.
#[test]
fn tracks_tell_how_they_are_encrypted() {
    let file = encrypted_file(7, 0);
    let expected = [
        b"\x6D\x80\xB1\x62\x40\xAE\x50\x31\x81\x00\x50\x32\x81\x01\x50\x33\x81\x01\x50\x35\x9F".as_slice(),
        b"\x47\xE1\x81\x05\x47\xE2\x91the id of the key\x47\xE7\x84\x47\xE8\x81\x01",
    ];
    let count = |bytes: &[u8]| file.windows(bytes.len()).filter(|window| *window == bytes).count();
    assert_eq!((count(expected[0]), count(expected[1])), (3, 3));

    let reader = Reader::new(Cursor::new(&file)).unwrap();
    for track in &reader.header().tracks {
        assert_eq!(track.encryption, Some(Encryption::new(KEY_ID)));
    }
}

#[test]
fn nothing_is_written_in_clear_by_mistake() {
    let encryption = Encryption::new(KEY_ID);
    let new_muxer = |header: &SegmentHeader| Muxer::new_seekable(Cursor::new(Vec::new()), header.clone()).unwrap();
    let is_refused = |result: Result<(), MuxError>| matches!(result, Err(MuxError::InvalidHeader(_)));

    let encrypted = header(Some(&encryption));
    let mut muxer = new_muxer(&encrypted);
    assert!(is_refused(write_all(&mut muxer, &encrypted)));
    assert!(muxer.get_mut().get_ref().is_empty());

    let plain = header(None);
    assert!(is_refused(new_muxer(&plain).set_cipher(TestCipher(1), 0)));

    let mut mixed = header(Some(&encryption));
    mixed.tracks[1].encryption = Some(Encryption::new(OTHER_ID));
    assert!(is_refused(new_muxer(&mixed).set_cipher(TestCipher(1), 0)));

    // Only the sound is encrypted: the video is written first, then it is too late.
    let mut sound_only = header(None);
    sound_only.tracks[1].encryption = Some(encryption);
    let mut muxer = new_muxer(&sound_only);
    assert!(is_refused(write_all(&mut muxer, &sound_only)));
    assert!(!contains(muxer.get_mut().get_ref(), b"sound"));
    assert!(is_refused(muxer.set_cipher(TestCipher(1), 0)));

    for id in [vec![], vec![0; 513]] {
        let header = header(Some(&Encryption::new(id)));
        let result = Muxer::new_seekable(Cursor::new(Vec::new()), header);
        assert!(is_refused(result.map(|_| ())));
    }

    // Transparency has no encryption in the format.
    let mut muxer = new_muxer(&encrypted);
    muxer.set_cipher(TestCipher(1), 0).unwrap();
    let mut packet = Packet::new(Frame {
        track: encrypted.track_number(0).unwrap(),
        timestamp_ns: 0,
        is_keyframe: true,
        discard_padding_ns: None,
        data: b"frame",
    });
    let additions = [BlockAddition {
        id: 1,
        data: b"alpha".to_vec(),
    }];
    packet.additions = &additions;
    assert!(matches!(muxer.write_packet(packet), Err(MuxError::InvalidFrame(_))));
}

#[test]
fn a_key_is_absent_or_wrong() {
    let file = encrypted_file(7, 3);
    assert!(matches!(
        read(&file, None),
        Err(ParseError::Encoded {
            encoding: TrackEncoding::Encrypted,
            ..
        })
    ));

    let mut reader = Reader::new(Cursor::new(&file)).unwrap();
    let video = reader.header().track_number(0).unwrap();
    assert_eq!(reader.track_encoding(video), Some(TrackEncoding::Encrypted));
    reader.add_cipher(OTHER_ID, TestCipher(7));
    assert_eq!(reader.track_encoding(video), Some(TrackEncoding::Encrypted));
    reader.add_cipher(KEY_ID, TestCipher(8));
    assert_eq!(reader.track_encoding(video), None);

    // All the frames are refused, the sound as well, from the first one of the video.
    let mut errors = 0;
    loop {
        match reader.next_frame() {
            Ok(Some(packet)) => panic!("{packet:?}"),
            Ok(None) => break,
            Err(ParseError::WrongKey { .. }) => errors += 1,
            Err(error) => panic!("{error}"),
        }
    }
    assert_eq!(errors, 65);

    // The right key replaces it.
    reader.add_cipher(KEY_ID, TestCipher(7));
    assert_eq!(reader.seek(0).unwrap(), Some(0));
    assert_eq!(
        reader.next_frame().unwrap().unwrap().frame.data,
        keyframe("secret picture 0")
    );
    // The key is right, so a damaged key frame does not change this.
    assert_eq!(reader.seek(500_000_000).unwrap(), Some(400_000_000));
    assert!(reader.next_frame().unwrap().is_some());
}

/// The start of the frames of each codec tells whether the key is right.
#[test]
fn wrong_keys_are_found_with_all_codecs() {
    let vp9 = b"\x82\x49\x83\x42\0\x27\xF0\x16\x76\x06frame".as_slice();
    let av1 = b"\x0A\x0B\0\0\0\x24\xCF\x7F\x0D\xBF\xFF\x38\x08\x32\x06\x10frame".as_slice();
    for (codec, data) in [
        (CodecId::Vp8, keyframe("frame").as_slice()),
        (CodecId::Vp9, vp9),
        (CodecId::Av1, av1),
    ] {
        let mut track = Track::video(codec.clone(), Dimensions::new(640, 480));
        track.codec_private = Some(b"private".to_vec());
        track.encryption = Some(Encryption::new(KEY_ID));
        let mut header = SegmentHeader::new("test");
        let video = header.add_track(track).unwrap();
        let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
        muxer.set_cipher(TestCipher(7), 0).unwrap();
        for timestamp_ns in [0, 40_000_000] {
            let frame = Frame {
                track: video,
                timestamp_ns,
                is_keyframe: true,
                discard_padding_ns: None,
                data,
            };
            muxer.write_frame(frame).unwrap();
        }
        let file = muxer.finalize().unwrap().into_inner();
        assert_eq!(read(&file, Some(7)).unwrap()[1].3, data, "{codec:?}");
        for key in 100..3100 {
            let result = read(&file, Some(key));
            assert!(matches!(result, Err(ParseError::WrongKey { .. })), "{codec:?} {key}");
        }
    }
}

#[test]
fn copies_keep_the_encryption_or_change_the_key() {
    let (plain, file) = (plain_file(), encrypted_file(7, u64::MAX - 20));
    let expected = sorted(read(&plain, None).unwrap());
    let parse = |file: &[u8]| Recording::parse_with(Cursor::new(file.to_vec()), keep_all()).unwrap();
    let copy = |recording: Recording<_>| recording.remux(Cursor::new(Vec::new())).unwrap().into_inner();

    // Without the key, with the same bytes in the blocks.
    let same = copy(parse(&file));
    let as_set = |file: &[u8]| stored(file).into_iter().collect::<HashSet<_>>();
    assert_eq!(as_set(&same), as_set(&file));
    assert_eq!(sorted(read(&same, Some(7)).unwrap()), expected);
    assert_eq!(copy(parse(&same)), same);

    let mut recording = parse(&file);
    recording.add_cipher(KEY_ID, TestCipher(7));
    let decrypted = copy(recording);
    assert_eq!(sorted(read(&decrypted, None).unwrap()), expected);
    assert!(!contains(&decrypted, KEY_ID));

    // The order of the two calls does not matter.
    for adds_first in [true, false] {
        for new_id in [KEY_ID, OTHER_ID] {
            let mut recording = parse(&file);
            if adds_first {
                recording.add_cipher(KEY_ID, TestCipher(7));
            }
            recording.encrypt(Encryption::new(new_id), TestCipher(9), 1000);
            if !adds_first {
                recording.add_cipher(KEY_ID, TestCipher(7));
            }
            let changed = copy(recording);
            assert_eq!(sorted(read(&changed, Some(9)).unwrap()), expected);
            assert!(!contains(&changed, b"secret"));
            assert_eq!(contains(&changed, KEY_ID), new_id == KEY_ID);
            assert_eq!(stored(&changed)[0][1..9], 1000u64.to_be_bytes());
        }
    }

    let mut recording = parse(&plain);
    recording.encrypt(Encryption::new(KEY_ID), TestCipher(9), 5);
    let encrypted = copy(recording);
    assert_eq!(sorted(read(&encrypted, Some(9)).unwrap()), expected);
    assert!(!contains(&encrypted, b"secret"));
}

#[test]
fn copies_that_nobody_could_read_are_refused() {
    let file = encrypted_file(7, 0);
    let parse = || Recording::parse_with(Cursor::new(file.clone()), keep_all()).unwrap();
    let error = |recording: Recording<_>| recording.remux(Cursor::new(Vec::new())).unwrap_err();

    // Encrypted twice.
    let mut recording = parse();
    recording.encrypt(Encryption::new(OTHER_ID), TestCipher(9), 0);
    assert!(matches!(
        error(recording),
        RemuxError::Parse(ParseError::Encoded { .. })
    ));

    let mut recording = parse();
    recording.add_cipher(KEY_ID, TestCipher(8));
    assert!(matches!(
        error(recording),
        RemuxError::Parse(ParseError::WrongKey { .. })
    ));

    // The header tells something else.
    for encryption in [None, Some(Encryption::new(OTHER_ID))] {
        let mut recording = parse();
        recording.header_mut().tracks[0].encryption = encryption;
        assert!(matches!(error(recording), RemuxError::Mux(MuxError::InvalidHeader(_))));
    }

    // Frames that cannot be read are not given as if they could.
    let mut frames = parse().into_frames();
    assert!(matches!(
        frames.next_frame(),
        Err(RemuxError::Parse(ParseError::Encoded { .. }))
    ));
    let mut recording = parse();
    recording.add_cipher(KEY_ID, TestCipher(7));
    let mut frames = recording.into_frames();
    assert_eq!(frames.next_frame().unwrap().unwrap().data, keyframe("secret picture 0"));

    // By default, all the videos go to the last one, which can only have one key.
    let size = element(VIDEO, &[uint(PIXEL_WIDTH, 640), uint(PIXEL_HEIGHT, 480)].concat());
    let video = |number, settings: &[u8]| track(number, 1, b"V_VP8", &[&size, settings].concat());
    let encryption = file[file.windows(2).position(|bytes| bytes == b"\x6D\x80").unwrap()..][..52].to_vec();
    let blocks = [block(1, 0, KEYFRAME, b"\0one"), block(2, 0, KEYFRAME, b"\0two")];
    for (first, second, is_valid) in [
        (&encryption[..], &encryption[..], true),
        (&encryption, &[], false),
        (&[], &encryption, false),
    ] {
        let tracks = [video(1, first), video(2, second)];
        let file = files::Recording::new(&tracks, vec![cluster(0, &blocks)]).encode();
        assert_eq!(Recording::parse(Cursor::new(&file)).is_ok(), is_valid);
        let recording = Recording::parse_with(Cursor::new(&file), keep_all()).unwrap();
        assert!(recording.remux(Cursor::new(Vec::new())).is_ok());
    }
}

/// Frames that this crate reads but does not write.
#[test]
fn clear_and_partly_encrypted_frames_are_read() {
    let iv = 77u64.to_be_bytes();
    let mut secret = b"SECRETS".to_vec();
    TestCipher(7).apply(iv, &mut secret);
    let partitions = |offsets: &[u32], data: &[u8]| {
        let offsets: Vec<_> = offsets.iter().flat_map(|offset| offset.to_be_bytes()).collect();
        [
            &[3],
            &iv[..],
            &[u8::try_from(offsets.len() / 4).unwrap()],
            &offsets,
            data,
        ]
        .concat()
    };
    let parts = [b"ab", &secret[..3], b"cd", &secret[3..], b"e"].concat();
    let frames = [
        (b"\0clear".to_vec(), Some(b"clear".to_vec())),
        ([&[1], &iv[..], &secret].concat(), Some(b"SECRETS".to_vec())),
        // The other bits are reserved.
        ([&[0xFD], &iv[..], &secret].concat(), Some(b"SECRETS".to_vec())),
        (partitions(&[2, 5, 7, 11], &parts), Some(b"abSECcdRETSe".to_vec())),
        (partitions(&[0], &secret), Some(b"SECRETS".to_vec())),
        (partitions(&[], b"clear"), Some(b"clear".to_vec())),
        (partitions(&[0, 7], &secret), Some(b"SECRETS".to_vec())),
        (partitions(&[5, 2], &secret), None),
        (partitions(&[8], &secret), None),
        (partitions(&[1, 2], b"")[..12].to_vec(), None),
        (vec![1, 2, 3], None),
        (vec![3; 9], None),
    ];
    let size = element(VIDEO, &[uint(PIXEL_WIDTH, 640), uint(PIXEL_HEIGHT, 480)].concat());
    let file = encrypted_file(7, 0);
    let encryption = &file[file.windows(2).position(|bytes| bytes == b"\x6D\x80").unwrap()..][..52];
    let tracks = [track(1, 1, b"V_VP8", &[&size, encryption].concat())];
    let blocks: Vec<_> = frames.iter().map(|(data, _)| block(1, 0, DELTA, data)).collect();
    let file = files::Recording::new(&tracks, vec![cluster(0, &blocks)]).encode();

    let mut reader = Reader::new(Cursor::new(&file)).unwrap();
    reader.add_cipher(KEY_ID, TestCipher(7));
    for (_, expected) in &frames {
        match (reader.next_frame(), expected) {
            (Ok(Some(packet)), Some(expected)) => assert_eq!(packet.frame.data, expected),
            (Err(ParseError::Invalid { .. }), None) => {}
            (result, _) => panic!("{result:?} instead of {expected:?}"),
        }
    }
    assert!(reader.next_frame().unwrap().is_none());
}

#[test]
fn other_encryptions_are_not_read() {
    let good = b"\x47\xE1\x81\x05\x47\xE2\x82id\x47\xE7\x84\x47\xE8\x81\x01".as_slice();
    let read_encryption = |settings: &[u8]| {
        let encoding = [uint(CONTENT_ENCODING_TYPE, 1), element(0x5035, settings)].concat();
        let encodings = element(CONTENT_ENCODINGS, &element(CONTENT_ENCODING, &encoding));
        let size = element(VIDEO, &[uint(PIXEL_WIDTH, 640), uint(PIXEL_HEIGHT, 480)].concat());
        let tracks = [track(1, 1, b"V_VP8", &[size, encodings].concat())];
        let blocks = [block(1, 0, KEYFRAME, b"\0frame")];
        let file = files::Recording::new(&tracks, vec![cluster(0, &blocks)]).encode();
        let reader = Reader::new(Cursor::new(&file)).unwrap();
        let encryption = reader.header().tracks[0].encryption.clone();
        assert_eq!(
            reader.track_encoding(reader.header().track_number(0).unwrap()),
            Some(TrackEncoding::Encrypted)
        );
        assert_eq!(Recording::parse(Cursor::new(&file)).is_ok(), encryption.is_some());
        encryption
    };
    let replace = |index: usize, byte: u8| {
        let mut settings = good.to_vec();
        settings[index] = byte;
        settings
    };
    assert_eq!(read_encryption(good), Some(Encryption::new(*b"id")));
    // Without the mode, which only has one value in WebM.
    assert_eq!(read_encryption(&good[..9]), Some(Encryption::new(*b"id")));
    assert_eq!(read_encryption(&replace(3, 3)), None);
    assert_eq!(read_encryption(&replace(15, 2)), None);
    assert_eq!(read_encryption(b"\x47\xE1\x81\x05"), None);
    assert_eq!(read_encryption(b""), None);
}

#[test]
fn files_are_not_touched_when_a_key_is_wrong() {
    let path = |name: &str| std::env::temp_dir().join(format!("xmf-webm-{}-{name}", process::id()));
    let (input, output) = (path("encrypted.webm"), path("copy.webm"));
    fs::write(&input, encrypted_file(7, 0)).unwrap();
    let change = |key: u64| {
        remux_file_changed(&input, &output, keep_all(), |recording| {
            recording.add_cipher(KEY_ID, TestCipher(key));
            Ok(())
        })
    };
    let result = change(8);
    assert!(matches!(result, Err(RemuxError::Parse(ParseError::WrongKey { .. }))));
    assert!(!output.exists());
    change(7).unwrap();
    assert!(read(&fs::read(&output).unwrap(), None).is_ok());
    remux_file(&input, &output).unwrap();
    let copy = fs::read(&output).unwrap();
    assert!(!contains(&copy, b"secret") && read(&copy, Some(7)).is_ok());
    fs::remove_file(&input).unwrap();
    fs::remove_file(&output).unwrap();
}

#[test]
fn a_damaged_keyframe_does_not_make_the_key_wrong() {
    let damaged = |count: usize| {
        let mut file = encrypted_file(7, 0);
        let keyframes = stored(&file)
            .into_iter()
            .filter(|data| data[0] == 1 && data.len() >= 9 + keyframe("secret picture 0").len());
        let keyframes: Vec<_> = keyframes.take(count).collect();
        for data in keyframes {
            let mut windows = file.windows(data.len());
            let offset = windows.position(|window| window == data).unwrap();
            // The start code of the picture, after the signal byte and the IV.
            file[offset + 9 + 3] ^= 0xFF;
        }
        file
    };
    let remux = |file: &[u8], key: u64| {
        let mut recording = Recording::parse_with(Cursor::new(file), keep_all()).unwrap();
        recording.add_cipher(KEY_ID, TestCipher(key));
        recording.remux(Cursor::new(Vec::new())).map(Cursor::into_inner)
    };
    let file = damaged(1);
    let copy = read(&remux(&file, 7).unwrap(), None).unwrap();
    let whole = sorted(read(&plain_file(), None).unwrap());
    let changed = sorted(copy)
        .into_iter()
        .zip(whole)
        .filter(|(copied, whole)| copied != whole);
    assert_eq!(changed.count(), 1);

    let is_wrong = |result| matches!(result, Err(RemuxError::Parse(ParseError::WrongKey { .. })));
    assert!(is_wrong(remux(&file, 8)));
    // Nothing shows that the key is right.
    assert!(is_wrong(remux(&damaged(usize::MAX), 7)));
}

#[test]
fn damaged_encrypted_files_are_read_without_panics() {
    let file = encrypted_file(7, 0);
    let mut random = Random(1);
    for _ in 0..3000 {
        let mut damaged = file.clone();
        for _ in 0..=random.below(4) {
            let index = random.below(damaged.len());
            damaged[index] = random.byte();
        }
        let Ok(mut reader) = Reader::new(Cursor::new(&damaged)) else {
            continue;
        };
        reader.add_cipher(KEY_ID, TestCipher(7));
        let mut count = 0;
        while !matches!(reader.next_frame(), Ok(None)) {
            count += 1;
            assert!(count <= damaged.len());
        }
        if let Ok(mut recording) = Recording::parse_with(Cursor::new(&damaged), keep_all()) {
            recording.add_cipher(KEY_ID, TestCipher(7));
            recording.encrypt(Encryption::new(OTHER_ID), TestCipher(8), 0);
            if let Ok(copy) = recording.remux(Cursor::new(Vec::new())) {
                assert!(!contains(copy.get_ref(), b"secret"));
            }
        }
    }
}

#[test]
fn keys_are_not_shown() {
    let header = header(Some(&Encryption::new(KEY_ID)));
    let mut muxer = Muxer::new_seekable(Cursor::new(Vec::new()), header).unwrap();
    muxer.set_cipher(TestCipher(123_456_789), 0).unwrap();
    let mut reader = Reader::new(Cursor::new(encrypted_file(7, 0))).unwrap();
    reader.add_cipher(KEY_ID, TestCipher(123_456_789));
    assert!(!format!("{muxer:?} {reader:?}").contains("123456789"));
}
