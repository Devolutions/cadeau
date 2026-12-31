//! Checks that reading goes on after an error of the input, for instance of a network disk, without losing anything.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::rc::Rc;

use xmf_webm::{ParseError, Reader};

use crate::corrupted::Random;
use crate::encryption::{encrypted_file, TestCipher, KEY_ID};
use crate::files::comparable_recordings;
use crate::matroska::file_with_matroska_webvtt;
use crate::reader::{generate, ALL_CUES};

struct Blocks {
    bytes: Vec<u8>,
    block_len: usize,
    /// Whether each block was asked for.
    are_ready: Vec<bool>,
    /// Where the input was already moved to.
    targets: BTreeSet<u64>,
    error_count: usize,
}

/// Input where the first read of each block fails, and the first seek to each position.
#[derive(Clone)]
struct Unreliable {
    blocks: Rc<RefCell<Blocks>>,
    position: usize,
}

impl Unreliable {
    fn new(bytes: &[u8], block_len: usize) -> Self {
        let blocks = Blocks {
            bytes: bytes.to_vec(),
            block_len,
            are_ready: vec![false; bytes.len() / block_len + 1],
            targets: BTreeSet::new(),
            error_count: 0,
        };
        Self {
            blocks: Rc::new(RefCell::new(blocks)),
            position: 0,
        }
    }

    /// Makes everything fail once again.
    fn forget(&self) {
        let blocks = &mut *self.blocks.borrow_mut();
        blocks.are_ready.fill(false);
        blocks.targets.clear();
    }

    fn error_count(&self) -> usize {
        self.blocks.borrow().error_count
    }
}

impl Read for Unreliable {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let blocks = &mut *self.blocks.borrow_mut();
        let block = self.position / blocks.block_len;
        if self.position < blocks.bytes.len() && !blocks.are_ready[block] {
            blocks.are_ready[block] = true;
            blocks.error_count += 1;
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let end = blocks.bytes.len().min((block + 1) * blocks.block_len);
        let count = blocks.bytes.get(self.position..end).unwrap_or(&[]).read(buffer)?;
        self.position += count;
        Ok(count)
    }
}

impl Seek for Unreliable {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let blocks = &mut *self.blocks.borrow_mut();
        let position = match target {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(offset) => (self.position as u64).checked_add_signed(offset),
            SeekFrom::End(offset) => (blocks.bytes.len() as u64).checked_add_signed(offset),
        };
        let position = position.ok_or(io::ErrorKind::InvalidInput)?;
        if blocks.targets.insert(position) {
            blocks.error_count += 1;
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.position = usize::try_from(position).expect("small file");
        Ok(position)
    }
}

/// Does the same thing until the input no longer fails.
fn retry<T>(mut action: impl FnMut() -> Result<T, ParseError>) -> Result<T, ParseError> {
    loop {
        match action() {
            Err(ParseError::Io(_)) => {}
            result => return result,
        }
    }
}

/// Reads all that is left: the frames with their details, and the errors that are not those of the input.
fn read_all<R: Read + Seek>(reader: &mut Reader<R>) -> Vec<String> {
    let mut all = Vec::new();
    loop {
        all.push(match reader.next_frame() {
            Ok(Some(packet)) => format!("{packet:?}"),
            Ok(None) => return all,
            Err(ParseError::Io(_)) => continue,
            Err(error) => error.to_string(),
        });
    }
}

/// Compares a reader whose input fails with one whose input does not.
fn check(name: &str, bytes: &[u8], block_len: usize, times: &[u64]) {
    let input = Unreliable::new(bytes, block_len);
    let reader = retry(|| Reader::new_matroska(input.clone()));
    let (mut reader, mut expected) = match (reader, Reader::new_matroska(Cursor::new(bytes))) {
        (Ok(reader), Ok(expected)) => (reader, expected),
        (found, expected) => {
            let found = found.err().map(|error| error.to_string());
            assert_eq!(found, expected.err().map(|error| error.to_string()), "{name}");
            return;
        }
    };
    for id in [KEY_ID, b"another id"] {
        expected.add_cipher(id, TestCipher(1));
        reader.add_cipher(id, TestCipher(1));
    }
    assert_eq!(reader.header(), expected.header(), "{name}");
    assert_eq!(reader.duration_ns(), expected.duration_ns(), "{name}");
    assert_eq!(read_all(&mut reader), read_all(&mut expected), "{name}");
    assert!(input.error_count() > 0);
    for time in times {
        input.forget();
        let found = retry(|| reader.seek(*time)).expect("seek");
        assert_eq!(found, expected.seek(*time).expect("seek"), "{name}, {time}");
        input.forget();
        assert_eq!(read_all(&mut reader), read_all(&mut expected), "{name}, {time}");
    }
    input.forget();
    retry(|| reader.refresh()).expect("refresh");
    assert_eq!(reader.header(), expected.header(), "{name}");
}

#[test]
fn nothing_is_lost_when_each_read_fails_once() {
    let mut files = comparable_recordings();
    files.push(("encrypted", encrypted_file(1, 5)));
    files.push(("wrong key", encrypted_file(2, 5)));
    files.push(("texts of Matroska", file_with_matroska_webvtt().encode()));
    for (name, bytes) in files {
        for block_len in [1, 7, 100, 65_536] {
            check(name, &bytes, block_len, &[0, 100_000_000, u64::MAX]);
        }
    }
}

#[test]
fn seeking_goes_on_after_errors_of_the_input() {
    let mut random = Random(21);
    for index in 0..60 {
        for cues in ALL_CUES {
            let file = generate(&mut random, cues, index % 2 == 0);
            let end = file.packets.last().map_or(0, |packet| packet.1) + 50;
            let times = [random.next() % end, random.next() % end, u64::MAX].map(|time| time.saturating_mul(1_000_000));
            let block_len = 1 + random.below(300);
            check(&format!("{index} {cues:?}"), &file.bytes, block_len, &times);
        }
    }
}

/// The seek can be given up.
#[test]
fn a_seek_that_fails_does_not_move() {
    let mut random = Random(22);
    for index in 0..60 {
        let file = generate(&mut random, ALL_CUES[index % 6], index % 4 < 2);
        let all = read_all(&mut Reader::new_matroska(Cursor::new(&file.bytes)).expect("open the file"));
        let input = Unreliable::new(&file.bytes, 50);
        let mut reader = retry(|| Reader::new_matroska(input.clone())).expect("open the file");
        let count = random.below(all.len() + 1);
        for _ in 0..count {
            retry(|| reader.next_frame().map(|_| ())).expect("read");
        }
        input.forget();
        if matches!(reader.seek(random.next() % 2_000_000_000), Err(ParseError::Io(_))) {
            assert_eq!(read_all(&mut reader), all[count..], "{index}");
        }
    }
}
