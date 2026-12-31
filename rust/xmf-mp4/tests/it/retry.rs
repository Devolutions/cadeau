//! Checks that reading goes on after an error of the input, for instance of a network disk, without losing anything.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::rc::Rc;

use xmf_mp4::{Frames, ParseError, Recording};

use crate::corrupted::files;

struct Blocks {
    bytes: Vec<u8>,
    block_len: usize,
    /// Whether each block was asked for.
    are_ready: Vec<bool>,
    /// Where the input was already moved to.
    targets: BTreeSet<u64>,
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
}

impl Read for Unreliable {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let blocks = &mut *self.blocks.borrow_mut();
        let block = self.position / blocks.block_len;
        if self.position < blocks.bytes.len() && !blocks.are_ready[block] {
            blocks.are_ready[block] = true;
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
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.position = usize::try_from(position).expect("small file");
        Ok(position)
    }
}

/// Reads all that is left: the frames, and the errors that are not those of the input.
fn read_all<R: Read + Seek>(frames: &mut Frames<R>) -> Vec<String> {
    let mut all = Vec::new();
    loop {
        all.push(match frames.next_frame() {
            Ok(Some(frame)) => format!("{frame:?}"),
            Ok(None) => return all,
            Err(ParseError::Io(_)) => continue,
            Err(error) => error.to_string(),
        });
    }
}

fn open(input: &Unreliable) -> Result<Recording<Unreliable>, ParseError> {
    loop {
        match Recording::parse(input.clone()) {
            Err(ParseError::Io(_)) => {}
            result => return result,
        }
    }
}

/// Compares a reader whose input fails with one whose input does not.
fn check(bytes: &[u8], block_len: usize) -> usize {
    let input = Unreliable::new(bytes, block_len);
    let expected = match Recording::parse(Cursor::new(bytes)) {
        Ok(recording) => recording,
        Err(error) => {
            let found = open(&input).err().map(|error| error.to_string());
            assert_eq!(found, Some(error.to_string()));
            return 0;
        }
    };
    let recording = open(&input).expect("open the file");
    assert_eq!(recording.frame_count(), expected.frame_count());
    assert_eq!(recording.tags(), expected.tags());
    let (mut frames, mut expected) = (recording.into_frames(), expected.into_frames());
    let all = read_all(&mut expected);
    assert_eq!(read_all(&mut frames), all);
    for time_ns in [0, 60_000_000, u64::MAX] {
        input.forget();
        assert_eq!(frames.seek(time_ns), expected.seek(time_ns));
        assert_eq!(read_all(&mut frames), read_all(&mut expected));
    }
    all.len()
}

#[test]
fn nothing_is_lost_when_each_read_fails_once() {
    for file in files() {
        for block_len in [1, 7, 100, 65_536] {
            assert!(check(&file, block_len) > 0);
        }
    }
}

/// Files that lost their index, whose fragments are found in another way.
#[test]
fn interrupted_files_are_opened_after_errors_of_the_input() {
    for file in files() {
        for len in (0..file.len()).step_by(5) {
            check(&file[..len], 64);
        }
    }
}
