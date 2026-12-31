//! The parts of a file that the page has got.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Seek, SeekFrom};
use std::rc::Rc;

/// The page gets the file by blocks of this size, or by several at once.
pub const BLOCK_LEN: u64 = 64 * 1024;

/// How much is given at once. The readers fill a buffer of 64 KiB after each jump, but often use a few bytes of it.
const MAX_READ_LEN: usize = 4 * 1024;

#[derive(Debug)]
struct Blocks {
    file_len: u64,
    /// The blocks by number, and the numbers in the order in which they came.
    blocks: BTreeMap<u64, Vec<u8>>,
    order: VecDeque<u64>,
    max_count: usize,
    missing: Option<u64>,
}

/// A file whose blocks come later. Reading one that is absent fails with [`io::ErrorKind::WouldBlock`], and
/// [`missing`](Self::missing) then tells which one. All the copies have the same blocks, but their own position.
#[derive(Debug, Clone)]
pub(crate) struct Input {
    blocks: Rc<RefCell<Blocks>>,
    position: u64,
}

impl Input {
    pub(crate) fn new(file_len: u64) -> Self {
        Self {
            blocks: Rc::new(RefCell::new(Blocks {
                file_len,
                blocks: BTreeMap::new(),
                order: VecDeque::new(),
                max_count: usize::MAX,
                missing: None,
            })),
            position: 0,
        }
    }

    /// Returns the position in the file of the block that the last read needed.
    pub(crate) fn missing(&self) -> Option<u64> {
        self.blocks.borrow().missing.map(|number| number * BLOCK_LEN)
    }

    /// Adds bytes of the file. Only the blocks that are complete are kept. Returns `false` if there is none.
    pub(crate) fn push(&self, offset: u64, bytes: &[u8]) -> bool {
        let this = &mut *self.blocks.borrow_mut();
        let first = offset.div_ceil(BLOCK_LEN);
        let skipped = first.saturating_mul(BLOCK_LEN).saturating_sub(offset);
        let bytes = usize::try_from(skipped).ok().and_then(|skipped| bytes.get(skipped..));
        let mut is_used = false;
        for (number, block) in (first..).zip(bytes.unwrap_or_default().chunks(usize_of(BLOCK_LEN))) {
            let start = number * BLOCK_LEN;
            if start >= this.file_len || block.len() as u64 != BLOCK_LEN.min(this.file_len - start) {
                break;
            }
            if this.blocks.insert(number, block.to_vec()).is_none() {
                this.order.push_back(number);
            }
            if this.missing == Some(number) {
                this.missing = None;
            }
            is_used = true;
        }
        this.forget();
        is_used
    }

    /// Sets how many bytes are kept. The blocks that came first are forgotten first.
    pub(crate) fn set_max_len(&self, len: u64) {
        let this = &mut *self.blocks.borrow_mut();
        this.max_count = usize::try_from(len / BLOCK_LEN).unwrap_or(usize::MAX);
        this.forget();
    }

    /// How many bytes are kept now.
    pub(crate) fn len(&self) -> u64 {
        self.blocks.borrow().order.len() as u64 * BLOCK_LEN
    }
}

impl Blocks {
    fn forget(&mut self) {
        while self.order.len() > self.max_count {
            if let Some(number) = self.order.pop_front() {
                self.blocks.remove(&number);
            }
        }
    }
}

fn usize_of(len: u64) -> usize {
    usize::try_from(len).unwrap_or(usize::MAX)
}

impl Read for Input {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let this = &mut *self.blocks.borrow_mut();
        if self.position >= this.file_len || buffer.is_empty() {
            return Ok(0);
        }
        let number = self.position / BLOCK_LEN;
        let Some(block) = this.blocks.get(&number) else {
            this.missing = Some(number);
            return Err(io::ErrorKind::WouldBlock.into());
        };
        let rest = block.get(usize_of(self.position % BLOCK_LEN)..).unwrap_or_default();
        let len = rest.len().min(buffer.len()).min(MAX_READ_LEN);
        buffer[..len].copy_from_slice(&rest[..len]);
        self.position += len as u64;
        Ok(len)
    }
}

impl Seek for Input {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let position = match target {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::End(offset) => self.blocks.borrow().file_len.checked_add_signed(offset),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
        };
        self.position = position.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(value: u8) -> Vec<u8> {
        vec![value; usize_of(BLOCK_LEN)]
    }

    #[test]
    fn reading_tells_which_block_is_missing() {
        let mut input = Input::new(3 * BLOCK_LEN - 10);
        assert_eq!(input.missing(), None);
        input.seek(SeekFrom::Start(BLOCK_LEN + 5)).expect("seek");
        let error = input.read(&mut [0; 8]).expect_err("nothing is there");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(input.missing(), Some(BLOCK_LEN));

        assert!(input.push(0, &block(1)));
        assert_eq!(input.missing(), Some(BLOCK_LEN), "another block");
        assert!(!input.push(BLOCK_LEN, &[2; 100]), "a part of a block");
        // From the middle of a block to the end of the file.
        let rest = [vec![9; 100], block(2), block(3)[10..].to_vec()].concat();
        assert!(input.push(BLOCK_LEN - 100, &rest));
        assert_eq!(input.missing(), None);

        let mut all = Vec::new();
        input.seek(SeekFrom::Start(0)).expect("seek");
        input.read_to_end(&mut all).expect("everything is there");
        assert!(all == [block(1), block(2), block(3)[10..].to_vec()].concat());
    }

    #[test]
    fn the_first_blocks_are_forgotten() {
        let input = Input::new(10 * BLOCK_LEN);
        assert!(input.push(0, &[block(0), block(1), block(2)].concat()));
        input.set_max_len(2 * BLOCK_LEN);
        assert_eq!(input.len(), 2 * BLOCK_LEN);
        assert!(input.push(8 * BLOCK_LEN, &block(8)));
        let mut copy = input;
        for (number, is_there) in [(0, false), (1, false), (2, true), (8, true)] {
            copy.seek(SeekFrom::Start(number * BLOCK_LEN)).expect("seek");
            assert_eq!(copy.read(&mut [0]).is_ok(), is_there, "{number}");
        }
    }
}
