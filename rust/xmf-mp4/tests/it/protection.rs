//! Tests of encrypted files, with a cipher that is easy to follow. `xmf-aes` has the real one.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::rc::Rc;

use xmf_mp4::file::{
    AudioSettings, BlockCipher, Chapter, CodecName, Cue, CutStart, Encryption, KeyId, Layout, Movie, MovieBuilder,
    NewPacket, NewTrack, PcmFormat, Reader, Scheme, SplitLimits, TrackFormat, VideoSettings, WriteError,
};
use xmf_mp4::Dimensions;

use crate::foreign::{ints, make_box};
use crate::reader::{audio_entry, file, packets, read, sizes, tables, video_entry, ReadPacket, TestTrack, DATA_START};

const FIRST_ID: KeyId = [0xA1; 16];
const SECOND_ID: KeyId = [0xB2; 16];

const LAYOUTS: [Layout; 3] = [
    Layout::IndexFirst,
    Layout::IndexLast,
    Layout::Fragments {
        min_duration_ns: 1_000_000_000,
    },
];

/// Version 1, units with a size of 4 bytes, and a parameter set of one byte.
const AVCC: &[u8] = &[1, 66, 0, 30, 0xFF, 0xE1, 0, 1, 0x67, 0];

pub(crate) type TestMovie = Movie<Cursor<Vec<u8>>>;

/// Moves and changes the bytes of each block.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Toy(u8);

impl Toy {
    fn encrypt(self, block: [u8; 16]) -> [u8; 16] {
        let number = |position: usize| u8::try_from(position).expect("small number");
        std::array::from_fn(|position| (block[(position + 1) % 16] ^ self.0).rotate_left(3) ^ number(position))
    }

    fn decrypt(self, block: [u8; 16]) -> [u8; 16] {
        let number = |position: usize| u8::try_from(position).expect("small number");
        std::array::from_fn(|position| {
            let source = (position + 15) % 16;
            (block[source] ^ number(source)).rotate_right(3) ^ self.0
        })
    }
}

impl BlockCipher for Toy {
    fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        blocks.iter_mut().for_each(|block| *block = self.encrypt(*block));
    }

    fn decrypt_blocks(&self, blocks: &mut [[u8; 16]]) {
        blocks.iter_mut().for_each(|block| *block = self.decrypt(*block));
    }
}

pub(crate) const FIRST: Toy = Toy(0x5A);
const SECOND: Toy = Toy(0x33);

fn bytes(len: usize, seed: usize) -> Vec<u8> {
    let byte = |position: usize| u8::try_from((position * 7 + seed * 31) % 251).expect("a byte");
    (0..len).map(byte).collect()
}

/// Puts the size of a unit in front of it.
fn unit(header: u8, len: usize, seed: usize) -> Vec<u8> {
    let size = u32::try_from(len).expect("small unit").to_be_bytes();
    [&size[..], &[header], &bytes(len - 1, seed)].concat()
}

/// Four seconds of video with a key frame each second, sound, sound without compression, texts and chapters.
pub(crate) fn movie() -> TestMovie {
    let mut builder = MovieBuilder::new();
    let format = TrackFormat::video(
        CodecName::H264,
        Some(AVCC.to_vec()),
        VideoSettings::new(Dimensions::new(320, 240)),
    );
    let video = builder.add_track(NewTrack::new(format, 1000)).expect("valid format");
    for number in 0..40usize {
        let is_keyframe = number % 10 == 0;
        // Some have two slices, and some are too short to be encrypted.
        let mut data = unit(6, 40, number);
        let header = if is_keyframe { 0x65 } else { 0x41 };
        data.extend(unit(header, 20 + number * 29, number));
        if number % 3 == 0 {
            data.extend(unit(header, 100 + number, number));
        }
        let time = i64::try_from(number * 100).expect("small number");
        let packet = NewPacket::new(time, &data).with_keyframe(is_keyframe);
        builder.push(video, &packet).expect("valid packet");
    }
    let format = TrackFormat::audio(CodecName::Aac, Some(vec![0x11, 0x90]), AudioSettings::new(2, 48_000.0));
    let sound = builder.add_track(NewTrack::new(format, 48_000)).expect("valid format");
    for number in 0..187usize {
        let data = bytes(10 + number * 5 % 300, number);
        let packet = NewPacket::new(i64::try_from(number * 1024).expect("small number"), &data);
        builder.push(sound, &packet.with_duration(1024)).expect("valid packet");
    }
    let format = CodecName::Pcm(PcmFormat::new_integer(16, false));
    let settings = AudioSettings::new(1, 8000.0);
    let raw = builder
        .add_track(NewTrack::new(TrackFormat::audio(format, None, settings), 8000))
        .expect("valid format");
    for number in 0..40usize {
        let data = bytes(1600, number);
        let packet = NewPacket::new(i64::try_from(number * 800).expect("small number"), &data);
        builder.push(raw, &packet.with_duration(800)).expect("valid packet");
    }
    for codec in [CodecName::TimedText, CodecName::WebVtt] {
        let track = NewTrack::new(TrackFormat::text(codec, None), 1000);
        let text = builder.add_track(track).expect("valid format");
        for start in [500, 2500] {
            let cue = Cue {
                start,
                end: start + 800,
                text: format!("A secret text that starts at {start} milliseconds"),
                ..Cue::default()
            };
            builder.push_cue(text, cue).expect("valid text");
        }
    }
    let clear = builder
        .finish(Cursor::new(Vec::new()))
        .expect("valid packets")
        .write(Vec::new(), Layout::IndexFirst);
    let mut movie = read(clear.expect("a vector does not fail")).into_movie();
    movie.set_chapters(&[chapter(0, "First"), chapter(2, "Second")]);
    movie
}

fn chapter(start: u64, title: &str) -> Chapter {
    Chapter {
        start_ns: start * 1_000_000_000,
        title: title.to_owned(),
    }
}

fn encryptions(id: KeyId) -> [Encryption; 2] {
    [Encryption::cenc(id, u64::MAX - 20), Encryption::cbcs(id, [9; 16])]
}

fn write(movie: &mut TestMovie, layout: Layout) -> Vec<u8> {
    movie.write(Vec::new(), layout).expect("the movie can be written")
}

/// Checks that the packets of each track are the same, without showing all their bytes.
fn check_same(packets: &[ReadPacket], expected: &[ReadPacket]) {
    // Another layout can have another order of the tracks.
    let by_track = |packets: &[ReadPacket]| {
        let mut packets = packets.to_vec();
        packets.sort_by_key(|packet| packet.0);
        packets
    };
    let (packets, expected) = (by_track(packets), by_track(expected));
    let show = |packet: &ReadPacket| {
        let (track, decode_time, time, duration, is_keyframe, data) = packet;
        let start = data[..data.len().min(80)].to_vec();
        (*track, *decode_time, *time, *duration, *is_keyframe, data.len(), start)
    };
    for (number, (packet, other)) in packets.iter().zip(&expected).enumerate() {
        assert_eq!(show(packet), show(other), "packet {number}");
        assert!(packet == other, "packet {number} has other data");
    }
    assert_eq!(packets.len(), expected.len());
}

/// Checks that files are the same, and tells where the first difference is.
fn check_same_file(file: &[u8], expected: &[u8]) {
    let difference = file.iter().zip(expected).position(|(byte, other)| byte != other);
    assert_eq!((file.len(), difference), (expected.len(), None));
}

/// Returns the packets of a file, decrypted with the first key.
fn decrypted(file: Vec<u8>) -> Vec<ReadPacket> {
    let mut reader = read(file);
    reader.add_key(FIRST_ID, FIRST);
    packets(&mut reader)
}

fn contains(file: &[u8], part: &[u8]) -> bool {
    file.windows(part.len()).any(|window| window == part)
}

#[test]
fn files_are_encrypted_and_decrypted() {
    for encryption in encryptions(FIRST_ID) {
        for layout in LAYOUTS {
            let clear = write(&mut movie(), layout);
            let expected = packets(&mut read(clear.clone()));
            let mut encrypted = movie();
            encrypted.encrypt(encryption.clone(), FIRST);
            let encrypted = write(&mut encrypted, layout);
            assert!(!contains(&encrypted, b"A secret text"));
            assert!(contains(&encrypted, b"Second"));

            // Everything is known without the key, except what the packets have.
            let mut reader = read(encrypted.clone());
            assert!(reader.damage().is_none());
            assert_eq!(reader.key_ids(), [FIRST_ID]);
            let chapters = reader.read_chapters().expect("valid chapters");
            assert_eq!(chapters[1].title, "Second");
            for (track, before) in reader.tracks().iter().zip(read(clear.clone()).tracks()) {
                let (entry, old) = (&track.entries[0], &before.entries[0]);
                assert_eq!((entry.codec(), entry.format()), (old.codec(), old.format()));
                // The chapters are also in the list, which is clear.
                let protection = entry.protection().map(|found| (found.scheme, found.key_id));
                let is_chapters = track.id == 6;
                assert_eq!(protection.is_none(), is_chapters);
                if let Some(found) = protection {
                    assert_eq!(found, (encryption.scheme(), FIRST_ID));
                }
            }
            let mut count = 0;
            while let Some(packet) = reader.next_packet().expect("the packets are in the file") {
                let (_, _, _, _, is_keyframe, data) = &expected[count];
                assert_eq!((packet.data.len(), packet.is_keyframe), (data.len(), *is_keyframe));
                assert_eq!(packet.is_encrypted, packet.track != 5);
                if packet.track == 0 {
                    // The first unit and the start of the second one have no secret.
                    assert_eq!(packet.data[..64], data[..64]);
                }
                if data.len() > 150 && packet.track != 5 {
                    assert_ne!(packet.data, &data[..]);
                }
                count += 1;
            }
            assert_eq!(count, expected.len());

            check_same(&decrypted(encrypted.clone()), &expected);
            // The file is the same as if it had never been encrypted.
            let mut back = read(encrypted).into_movie();
            back.decrypt();
            back.add_key(FIRST_ID, FIRST);
            // The sound without compression is then in other packets.
            let others = |mut packets: Vec<ReadPacket>| {
                packets.retain(|packet| packet.0 != 2);
                packets
            };
            let found = packets(&mut read(write(&mut back, layout)));
            check_same(&others(found), &others(expected));
            let mut clear = read(clear).into_movie();
            for movie in [&mut back, &mut clear] {
                movie.retain_tracks(|track| track.id != 3);
            }
            check_same_file(&write(&mut back, layout), &write(&mut clear, layout));
        }
    }
}

#[test]
fn encrypted_files_are_copied_without_the_key() {
    for encryption in encryptions(FIRST_ID) {
        for layouts in [[0, 2], [2, 0], [1, 1], [2, 2]] {
            let mut first = movie();
            first.encrypt(encryption.clone(), FIRST);
            let first = write(&mut first, LAYOUTS[layouts[0]]);
            let mut copy = read(first.clone()).into_movie();
            let copy = write(&mut copy, LAYOUTS[layouts[1]]);
            assert_eq!(read(copy.clone()).key_ids(), [FIRST_ID]);
            assert!(contains(&copy, b"pssh"));
            check_same(&decrypted(copy), &decrypted(first));
        }
    }
}

/// A file in memory that the test can read after the movie has written it.
#[derive(Debug, Clone, Default)]
struct Shared(Rc<RefCell<Vec<u8>>>);

impl Write for Shared {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Splits a movie into files of two seconds.
fn split(movie: &mut TestMovie) -> Vec<Vec<u8>> {
    let limits = SplitLimits {
        max_duration_ns: Some(2_000_000_000),
        max_size: None,
    };
    let mut files: Vec<Shared> = Vec::new();
    let create = |_| {
        files.push(Shared::default());
        Ok(files[files.len() - 1].clone())
    };
    movie.split(limits, create).expect("the movie can be split");
    files.iter().map(|file| file.0.borrow().clone()).collect()
}

/// Cuts a movie, joins the part with the whole movie, and splits the result.
fn edit(movie: &mut TestMovie, other: TestMovie) -> Vec<Vec<u8>> {
    movie
        .cut(1_200_000_000, Some(3_100_000_000), CutStart::Exact)
        .expect("the part has packets");
    movie.append(other).expect("the tracks are the same");
    split(movie)
}

#[test]
fn edits_keep_the_encryption() {
    for encryption in encryptions(FIRST_ID) {
        {
            let clear = edit(&mut movie(), movie());
            let encrypted = || {
                let mut movie = movie();
                movie.encrypt(encryption.clone(), FIRST);
                read(write(&mut movie, Layout::IndexFirst)).into_movie()
            };
            // Without the key.
            let edited = edit(&mut encrypted(), encrypted());
            assert!(clear.len() > 1 && clear.len() == edited.len());
            for (clear, edited) in clear.iter().zip(edited) {
                assert_eq!(read(edited.clone()).key_ids(), [FIRST_ID]);
                check_same(&decrypted(edited), &packets(&mut read(clear.clone())));
            }
            // The encryption changes while the movie is edited.
            let mut movie = encrypted();
            movie.add_key(FIRST_ID, FIRST);
            movie.encrypt(Encryption::cenc(SECOND_ID, 5), SECOND);
            let edited = edit(&mut movie, encrypted());
            for (clear, edited) in clear.iter().zip(&edited) {
                let mut reader = read(edited.clone());
                assert_eq!(reader.key_ids(), [SECOND_ID]);
                reader.add_key(SECOND_ID, SECOND);
                check_same(&packets(&mut reader), &packets(&mut read(clear.clone())));
            }
        }
    }
}

/// Returns the numbers of the packets that an encrypted file has in its `senc` boxes.
fn numbers(file: &[u8]) -> Vec<u64> {
    let mut numbers = Vec::new();
    let starts = file.windows(4).enumerate().filter(|(_, kind)| *kind == b"senc");
    for (start, _) in starts {
        let field = |at: usize, len: usize| {
            let bytes = &file[at..at + len];
            bytes.iter().fold(0u64, |value, byte| value << 8 | u64::from(*byte))
        };
        let has_parts = field(start + 4, 4) & 2 != 0;
        let mut at = start + 12;
        for _ in 0..field(start + 8, 4) {
            numbers.push(field(at, 8));
            at += 8;
            if has_parts {
                at += 2 + 6 * usize::try_from(field(at, 2)).expect("small number");
            }
        }
    }
    numbers
}

#[test]
fn no_number_is_used_twice() {
    let mut movie = movie();
    movie.encrypt(Encryption::cenc(FIRST_ID, 1000), FIRST);
    let mut all = HashMap::new();
    let mut total = 0;
    for file in split(&mut movie) {
        let mut packets = packets(&mut read(file.clone()));
        packets.retain(|packet| packet.0 != 5);
        packets.sort_by_key(|packet| packet.0);
        let numbers = numbers(&file);
        assert_eq!(numbers.len(), packets.len());
        total += packets.len();
        for (number, packet) in numbers.into_iter().zip(packets) {
            // Packets that are played in two files are the same there.
            let previous = all.insert(number, packet.5.clone());
            assert!(previous.map_or(true, |previous| previous == packet.5));
        }
    }
    assert!(total > 250 && all.len() > total - 10);
}

/// Fails once, after this number of reads.
struct FailsOnce {
    data: Cursor<Vec<u8>>,
    remaining: Rc<Cell<Option<usize>>>,
}

impl Read for FailsOnce {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self.remaining.get() {
            Some(0) => {
                self.remaining.set(None);
                return Err(io::ErrorKind::TimedOut.into());
            }
            remaining => self.remaining.set(remaining.map(|remaining| remaining - 1)),
        }
        self.data.read(buffer)
    }
}

impl Seek for FailsOnce {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.data.seek(position)
    }
}

#[test]
fn no_number_is_used_twice_after_an_error() {
    // The packets of several tracks are read before anything is written.
    let mut movie = movie();
    movie
        .append(crate::protection::movie())
        .expect("the tracks are the same");
    let mut file = write(&mut movie, Layout::IndexFirst);
    reverse_tracks(&mut file);

    let mut failures = 0;
    for reads in 0.. {
        let remaining = Rc::new(Cell::new(None));
        let input = FailsOnce {
            data: Cursor::new(file.clone()),
            remaining: Rc::clone(&remaining),
        };
        let mut movie = Reader::new(input).expect("valid file").into_movie();
        movie.encrypt(Encryption::cenc(FIRST_ID, 1000), FIRST);
        remaining.set(Some(reads));
        let first = movie.write(Vec::new(), Layout::IndexFirst);
        if first.is_ok() {
            break;
        }
        failures += 1;
        let output = movie
            .write(Vec::new(), Layout::IndexFirst)
            .expect("reading works again");
        let all = numbers(&output);
        let different: HashSet<_> = all.iter().collect();
        assert!(all.len() > 500 && different.len() == all.len(), "after {reads} reads");
    }
    assert!(failures > 5, "{failures}");
}

/// Changes the order of the tracks in the index.
fn reverse_tracks(file: &mut [u8]) {
    let start = file
        .windows(4)
        .position(|kind| kind == b"moov")
        .expect("there is an index")
        + 4;
    let len = |at: usize| {
        let bytes = file[at..at + 4].try_into().expect("four bytes");
        usize::try_from(u32::from_be_bytes(bytes)).expect("small box")
    };
    let end = start - 8 + len(start - 8);
    let (mut tracks, mut others, mut at) = (Vec::new(), Vec::new(), start);
    while at < end {
        let content = file[at..at + len(at)].to_vec();
        at += content.len();
        if content[4..8] == *b"trak" {
            tracks.push(content);
        } else {
            others.push(content);
        }
    }
    assert!(tracks.len() > 2);
    tracks.reverse();
    file[start..end].copy_from_slice(&[others, tracks].concat().concat());
}

#[test]
fn a_key_is_needed_to_change_the_encryption() {
    let mut encrypted = movie();
    encrypted.encrypt(Encryption::cenc(FIRST_ID, 1), FIRST);
    let file = write(&mut encrypted, Layout::IndexFirst);
    let mut movie = read(file.clone()).into_movie();
    assert_eq!(movie.key_ids(), [FIRST_ID]);
    movie.add_key(SECOND_ID, SECOND);
    movie.decrypt();
    let error = movie
        .write(Vec::new(), Layout::IndexFirst)
        .expect_err("the key is missing");
    assert!(matches!(error, WriteError::MissingKey(FIRST_ID)));
    assert_eq!(
        error.to_string(),
        "the packets are encrypted, and need the key a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1"
    );
    movie.add_key(FIRST_ID, FIRST);
    let clear = write(&mut movie, Layout::IndexFirst);
    assert!(!contains(&clear, b"pssh") && !contains(&clear, b"sinf"));

    // Keys that the reader has are for the movie too.
    let mut reader = read(file);
    reader.add_key(FIRST_ID, FIRST);
    let mut movie = reader.into_movie();
    movie.encrypt(Encryption::cbcs(SECOND_ID, [1; 16]), SECOND);
    let other = write(&mut movie, Layout::IndexFirst);
    assert_eq!(read(other).key_ids(), [SECOND_ID]);
}

/// What the packets of a file of another program are encrypted with.
#[derive(Debug, Clone, Copy)]
struct Method {
    scheme: Scheme,
    /// Blocks that are encrypted, and clear ones.
    pattern: (usize, usize),
    /// Zero if all the packets have the same vector.
    iv_len: usize,
    has_parts: bool,
}

/// Encrypts the parts of a packet, one block after the other, as the standard describes it.
fn encrypt(method: Method, key: Toy, iv: [u8; 16], parts: &[(usize, usize)], data: &mut [u8]) {
    let (encrypted, clear) = method.pattern;
    let has_pattern = encrypted > 0 && matches!(method.scheme, Scheme::Cens | Scheme::Cbcs);
    let xor = |block: &mut [u8], other: [u8; 16]| block.iter_mut().zip(other).for_each(|(byte, other)| *byte ^= other);
    let (mut chain, mut used) = (iv, 0usize);
    let mut position = 0;
    for (clear_len, encrypted_len) in parts {
        position += clear_len;
        let end = position + encrypted_len;
        if method.scheme == Scheme::Cbcs {
            chain = iv;
        }
        let mut number = 0;
        while position < end {
            let len = 16.min(end - position);
            let is_encrypted = !has_pattern || number % (encrypted + clear) < encrypted;
            number += 1;
            let block = &mut data[position..position + len];
            position += len;
            match method.scheme {
                _ if !is_encrypted => {}
                Scheme::Cenc => {
                    // Parts go on where the block of the previous one ended.
                    for byte in block {
                        let mut counter = iv;
                        let low = u64::from_be_bytes(iv[8..].try_into().expect("8 bytes"));
                        let low = low.wrapping_add((used / 16) as u64);
                        counter[8..].copy_from_slice(&low.to_be_bytes());
                        *byte ^= key.encrypt(counter)[used % 16];
                        used += 1;
                    }
                }
                _ if len < 16 => {}
                Scheme::Cens => {
                    let mut counter = iv;
                    let low = u64::from_be_bytes(iv[8..].try_into().expect("8 bytes"));
                    counter[8..].copy_from_slice(&low.wrapping_add((used / 16) as u64).to_be_bytes());
                    xor(block, key.encrypt(counter));
                    used += 16;
                }
                _ => {
                    xor(block, chain);
                    chain = key.encrypt((&*block).try_into().expect("a block"));
                    block.copy_from_slice(&chain);
                }
            }
        }
    }
}

/// Where a file has the vectors and the parts of its packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Storage {
    InTable,
    InTrack,
    /// Next to the packets, with the boxes that tell where.
    Apart,
}

/// The entry of the key of a track, or of a group if `version` is absent.
fn key_entry(method: Method, id: KeyId) -> Vec<u8> {
    let (encrypted, clear) = method.pattern;
    let byte = |value: usize| u8::try_from(value).expect("small number");
    let mut entry = vec![0, byte(encrypted << 4 | clear), 1, byte(method.iv_len)];
    entry.extend_from_slice(&id);
    if method.iv_len == 0 {
        entry.push(16);
        entry.extend_from_slice(&[7; 16]);
    }
    entry
}

/// Makes a file with a track of six packets. The fourth and the fifth have the second key, and the last one is clear.
fn foreign_file(method: Method, storage: Storage) -> (Vec<u8>, Vec<Vec<u8>>) {
    let clear: Vec<Vec<u8>> = [100, 57, 16, 433, 7, 64]
        .iter()
        .enumerate()
        .map(|(number, len)| bytes(*len, number))
        .collect();
    let mut data = Vec::new();
    let mut auxiliary = Vec::new();
    for (number, packet) in clear.iter().enumerate() {
        let len = packet.len();
        let mut iv = if method.iv_len == 0 { [7; 16] } else { [0; 16] };
        // The counter starts again at zero after a few blocks.
        iv[..method.iv_len].fill(0xFF);
        if method.iv_len > 0 {
            iv[3] = u8::try_from(number).expect("few packets");
        }
        let parts = match method.scheme {
            _ if !method.has_parts => vec![(0, len)],
            // Parts have whole blocks there.
            Scheme::Cbc1 if len >= 48 => vec![(3, 16), (len - 35, 16)],
            Scheme::Cbc1 => vec![(len, 0)],
            _ if len > 50 => vec![(3, 21), (5, len - 29)],
            _ => vec![(len - 1, 1)],
        };
        let mut packet = packet.clone();
        let mut entry = iv[..method.iv_len].to_vec();
        if method.has_parts {
            entry.extend_from_slice(&[0, u8::try_from(parts.len()).expect("few parts")]);
            for (clear, encrypted) in &parts {
                entry.extend_from_slice(&u16::try_from(*clear).expect("small part").to_be_bytes());
                entry.extend_from_slice(&u32::try_from(*encrypted).expect("small part").to_be_bytes());
            }
        }
        match number {
            0..=2 => encrypt(method, FIRST, iv, &parts, &mut packet),
            3 | 4 => encrypt(method, SECOND, iv, &parts, &mut packet),
            // Only the number of its parts is left.
            _ if method.has_parts && storage != Storage::Apart => entry = vec![0; 2],
            _ => entry.clear(),
        }
        data.extend_from_slice(&packet);
        auxiliary.push(entry);
    }

    let mut clear_group = key_entry(method, [0; 16]);
    clear_group.truncate(20);
    clear_group[2..4].fill(0);
    let groups = [key_entry(method, SECOND_ID), clear_group];
    let mut descriptions = [&[1, 0, 0, 0][..], b"seig", &ints(&[0, 2])].concat();
    for group in &groups {
        let len = u32::try_from(group.len()).expect("small group");
        descriptions.extend_from_slice(&len.to_be_bytes());
        descriptions.extend_from_slice(group);
    }
    let mut more = vec![
        make_box(b"sgpd", &[&descriptions]),
        make_box(b"sbgp", &[&[0; 4], b"seig", &ints(&[3, 3, 0, 2, 1, 1, 2])]),
    ];
    let lens: Vec<u8> = auxiliary
        .iter()
        .map(|entry| u8::try_from(entry.len()).expect("few parts"))
        .collect();
    let flags = if method.has_parts { 2 } else { 0 };
    let content = auxiliary.concat();
    let senc = make_box(b"senc", &[&ints(&[flags, 6]), &content]);
    let mut in_track = Vec::new();
    match storage {
        Storage::InTable => more.push(senc),
        Storage::InTrack => in_track = senc,
        Storage::Apart => {
            let offset = DATA_START + u32::try_from(data.len()).expect("small file");
            more.push(make_box(b"saiz", &[&[0; 5], &ints(&[6]), &lens]));
            more.push(make_box(b"saio", &[&ints(&[0, 1, offset])]));
            data.extend_from_slice(&content);
        }
    }
    let has_pattern = matches!(method.scheme, Scheme::Cens | Scheme::Cbcs);
    let usual = [&[u8::from(has_pattern), 0, 0, 0][..], &key_entry(method, FIRST_ID)].concat();
    let protection = make_box(
        b"sinf",
        &[
            &make_box(b"frma", &[b"xyzw"]),
            &make_box(b"schm", &[&[0; 4], method.scheme.as_str().as_bytes(), &[0, 1, 0, 0]]),
            &make_box(b"schi", &[&make_box(b"tenc", &[&usual])]),
        ],
    );
    let packet_sizes: Vec<u32> = clear
        .iter()
        .map(|packet| u32::try_from(packet.len()).expect("small packet"))
        .collect();
    let mut track = TestTrack::new(
        1,
        b"vide",
        video_entry(b"encv", &[protection]),
        &tables(6, 40, sizes(&packet_sizes), &more),
    );
    track.extras = in_track;
    (file(&data, &[track], &[]), clear)
}

fn methods() -> Vec<Method> {
    let mut methods = Vec::new();
    for has_parts in [false, true] {
        let mut add = |scheme, pattern, iv_len| {
            methods.push(Method {
                scheme,
                pattern,
                iv_len,
                has_parts,
            });
        };
        add(Scheme::Cenc, (0, 0), 8);
        add(Scheme::Cenc, (0, 0), 16);
        add(Scheme::Cens, (1, 9), 8);
        add(Scheme::Cens, (2, 1), 16);
        add(Scheme::Cbc1, (0, 0), 16);
        add(Scheme::Cbcs, (1, 9), 0);
        add(Scheme::Cbcs, (3, 2), 16);
        add(Scheme::Cbcs, (0, 0), 0);
    }
    methods
}

#[test]
fn all_schemes_are_read() {
    let data = |packets: Vec<ReadPacket>| -> Vec<Vec<u8>> { packets.into_iter().map(|packet| packet.5).collect() };
    for method in methods() {
        for storage in [Storage::InTable, Storage::InTrack, Storage::Apart] {
            let (file, clear) = foreign_file(method, storage);
            let with_keys = |file: Vec<u8>| {
                let mut reader = read(file);
                assert!(reader.damage().is_none(), "{method:?} {storage:?}");
                assert_eq!(reader.key_ids(), [FIRST_ID, SECOND_ID]);
                reader.add_key(FIRST_ID, FIRST);
                reader.add_key(SECOND_ID, SECOND);
                reader
            };
            assert_eq!(
                data(packets(&mut with_keys(file.clone()))),
                clear,
                "{method:?} {storage:?}"
            );

            // One key is not enough for all of them.
            let mut reader = read(file.clone());
            reader.add_key(FIRST_ID, FIRST);
            let mut states = Vec::new();
            while let Some(packet) = reader.next_packet().expect("the packets are in the file") {
                states.push(packet.is_encrypted);
            }
            assert_eq!(states, [false, false, false, true, true, false]);

            // Copies have the same keys for the same packets.
            for layout in LAYOUTS {
                let mut movie = read(file.clone()).into_movie();
                let copy = write(&mut movie, layout);
                assert_eq!(data(packets(&mut with_keys(copy))), clear, "{method:?} {layout:?}");
                let mut movie = with_keys(file.clone()).into_movie();
                movie.decrypt();
                let copy = write(&mut movie, layout);
                assert!(read(copy.clone()).key_ids().is_empty());
                assert_eq!(data(packets(&mut read(copy))), clear);
            }
        }
    }
}

#[test]
fn damaged_descriptions_are_told() {
    let method = methods()[0];
    let (valid, _) = foreign_file(method, Storage::InTable);
    let change = |from: &[u8], to: &[u8]| {
        let at = valid.windows(from.len()).position(|window| window == from);
        let at = at.expect("the file has it");
        let mut file = valid.clone();
        file[at..at + to.len()].copy_from_slice(to);
        file
    };
    // A scheme that nobody knows, no vectors, no settings, and no type for the samples without encryption.
    for file in [
        change(b"schm\0\0\0\0cenc", b"schm\0\0\0\0abcd"),
        change(b"senc", b"free"),
        change(b"tenc", b"free"),
        change(b"frma", b"free"),
        change(b"frmaxyzw", b"frmaencv"),
    ] {
        let mut reader = read(file.clone());
        reader.add_key(FIRST_ID, FIRST);
        reader.add_key(SECOND_ID, SECOND);
        let packet = reader.next_packet().expect("the packets are in the file");
        assert!(packet.expect("there is one").is_encrypted);
        let mut movie = read(file).into_movie();
        let result = movie.write(Vec::new(), Layout::IndexFirst);
        assert!(matches!(result, Err(WriteError::Encrypted)));
    }
}

#[test]
fn sound_of_quicktime_is_encrypted_as_a_whole() {
    let sound = [0u8; 400].map(|_| 3);
    let entry = audio_entry(b"sowt", 0, 16, &[]);
    let sizes = make_box(b"stsz", &[&ints(&[0, 1, 100])]);
    let clear = file(
        &sound,
        &[TestTrack::new(1, b"soun", entry, &tables(100, 1, sizes, &[]))],
        &[],
    );
    let mut movie = read(clear.clone()).into_movie();
    movie.encrypt(Encryption::cbcs(FIRST_ID, [3; 16]), FIRST);
    let file = write(&mut movie, Layout::IndexFirst);
    let mut reader = read(file);
    reader.add_key(FIRST_ID, FIRST);
    assert!(reader.tracks()[0].packet_count() < 5);
    let read_back: Vec<u8> = packets(&mut reader).into_iter().flat_map(|packet| packet.5).collect();
    assert_eq!(read_back, sound);
    let mut movie = Reader::into_movie(reader);
    movie.decrypt();
    let mut plain = read(clear).into_movie();
    check_same_file(
        &write(&mut movie, Layout::IndexFirst),
        &write(&mut plain, Layout::IndexFirst),
    );
}
