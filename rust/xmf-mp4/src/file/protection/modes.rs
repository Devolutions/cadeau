//! How blocks are put together to encrypt the parts of a sample.

use super::Scheme;

/// Size of a block of AES.
pub(super) const BLOCK_LEN: usize = 16;

type Block = [u8; BLOCK_LEN];

/// How many blocks a cipher gets at once, if there are as many.
const BATCH: usize = 64;

/// AES-128 with a key that the implementation holds.
///
/// This crate has no AES, so that applications can choose theirs. Each block is on its own: this crate does the rest.
pub trait BlockCipher {
    /// Encrypts each block.
    fn encrypt_blocks(&self, blocks: &mut [[u8; 16]]);

    /// Decrypts each block.
    fn decrypt_blocks(&self, blocks: &mut [[u8; 16]]);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Encrypt,
    Decrypt,
}

/// Blocks that are encrypted, and those that come after them and are not. Everything is encrypted when both are zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Pattern {
    pub(super) encrypted: u8,
    pub(super) clear: u8,
}

/// A clear part of a sample, then an encrypted one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Subsample {
    pub(super) clear: u16,
    pub(super) encrypted: u32,
}

/// Encrypts or decrypts a sample in its place. Without `subsamples`, it is encrypted as a whole.
///
/// Returns `None`, without having changed anything, if the parts are not those of a sample of this size.
pub(super) fn apply(
    cipher: &dyn BlockCipher,
    direction: Direction,
    scheme: Scheme,
    pattern: Pattern,
    iv: Block,
    subsamples: &[Subsample],
    data: &mut [u8],
) -> Option<()> {
    let whole = [(0, data.len())];
    let parts = subsamples.iter().map(|part| {
        let encrypted = usize::try_from(part.encrypted).unwrap_or(usize::MAX);
        (usize::from(part.clear), encrypted)
    });
    let parts: Vec<_> = if subsamples.is_empty() {
        whole.to_vec()
    } else {
        parts.collect()
    };
    let total = parts.iter().try_fold(0usize, |sum, (clear, encrypted)| {
        sum.checked_add(*clear)?.checked_add(*encrypted)
    });
    if total != Some(data.len()) {
        return None;
    }

    let pattern = match scheme {
        Scheme::Cenc | Scheme::Cbc1 => Pattern::default(),
        Scheme::Cens | Scheme::Cbcs => pattern,
    };
    let mut counter = Counter::new(iv);
    let mut chain = iv;
    let mut rest = data;
    for (clear, encrypted) in parts {
        let (part, next) = std::mem::take(&mut rest).split_at_mut(clear + encrypted);
        rest = next;
        let part = &mut part[clear..];
        if scheme == Scheme::Cbcs {
            chain = iv;
        }
        for_each_range(part, pattern, |range| match scheme {
            Scheme::Cenc => counter.apply(cipher, range),
            // With a pattern, there are only whole blocks.
            Scheme::Cens => {
                let len = range.len() / BLOCK_LEN * BLOCK_LEN;
                counter.apply(cipher, &mut range[..len]);
            }
            Scheme::Cbc1 | Scheme::Cbcs => match direction {
                Direction::Encrypt => chain_encrypt(cipher, &mut chain, range),
                Direction::Decrypt => chain_decrypt(cipher, &mut chain, range),
            },
        });
    }
    Some(())
}

/// Calls `visit` with what a pattern encrypts.
fn for_each_range(data: &mut [u8], pattern: Pattern, mut visit: impl FnMut(&mut [u8])) {
    let encrypted = usize::from(pattern.encrypted) * BLOCK_LEN;
    let period = encrypted + usize::from(pattern.clear) * BLOCK_LEN;
    if encrypted == 0 || period == encrypted {
        // A pattern that only has clear blocks is the one of a sample without a pattern.
        visit(data);
        return;
    }
    for group in data.chunks_mut(period) {
        let len = group.len().min(encrypted);
        visit(&mut group[..len]);
    }
}

/// The counter mode, which goes on from one part of a sample to the next one.
struct Counter {
    next: Block,
    stream: [Block; BATCH],
    /// Bytes of `stream` that are left at its end.
    left: usize,
    filled: usize,
}

impl Counter {
    fn new(iv: Block) -> Self {
        Self {
            next: iv,
            stream: [[0; BLOCK_LEN]; BATCH],
            left: 0,
            filled: 0,
        }
    }

    /// Prepares bytes for `needed` ones, up to what fits.
    fn fill(&mut self, cipher: &dyn BlockCipher, needed: usize) {
        let count = (needed.saturating_add(BLOCK_LEN - 1) / BLOCK_LEN).clamp(1, BATCH);
        let (fixed, number) = self.next.split_at(8);
        // Only the last 8 bytes count.
        let mut number = number.iter().fold(0u64, |number, byte| number << 8 | u64::from(*byte));
        let mut block = [0; BLOCK_LEN];
        block[..8].copy_from_slice(fixed);
        for target in &mut self.stream[..count] {
            block[8..].copy_from_slice(&number.to_be_bytes());
            *target = block;
            number = number.wrapping_add(1);
        }
        self.next[8..].copy_from_slice(&number.to_be_bytes());
        cipher.encrypt_blocks(&mut self.stream[..count]);
        self.filled = count * BLOCK_LEN;
        self.left = self.filled;
    }

    fn apply(&mut self, cipher: &dyn BlockCipher, mut data: &mut [u8]) {
        while !data.is_empty() {
            if self.left == 0 {
                self.fill(cipher, data.len());
            }
            let start = self.filled - self.left;
            let len = self.left.min(data.len());
            let (now, later) = data.split_at_mut(len);
            let blocks = &self.stream[start / BLOCK_LEN..];
            let first = start % BLOCK_LEN;
            if first == 0 {
                for (part, block) in now.chunks_mut(BLOCK_LEN).zip(blocks) {
                    part.iter_mut().zip(block).for_each(|(byte, other)| *byte ^= other);
                }
            } else {
                let bytes = blocks.iter().flatten().skip(first);
                now.iter_mut().zip(bytes).for_each(|(byte, other)| *byte ^= other);
            }
            self.left -= len;
            data = later;
        }
    }
}

fn xor(block: &mut Block, other: &[u8]) {
    block.iter_mut().zip(other).for_each(|(byte, other)| *byte ^= other);
}

/// Encrypts whole blocks, each one with the previous one. What is left at the end stays clear.
fn chain_encrypt(cipher: &dyn BlockCipher, chain: &mut Block, data: &mut [u8]) {
    for bytes in data.chunks_exact_mut(BLOCK_LEN) {
        let mut block = [*chain];
        xor(&mut block[0], bytes);
        cipher.encrypt_blocks(&mut block);
        bytes.copy_from_slice(&block[0]);
        *chain = block[0];
    }
}

fn chain_decrypt(cipher: &dyn BlockCipher, chain: &mut Block, data: &mut [u8]) {
    let whole = data.len() / BLOCK_LEN * BLOCK_LEN;
    let mut blocks = [[0; BLOCK_LEN]; BATCH];
    for bytes in data[..whole].chunks_mut(BATCH * BLOCK_LEN) {
        let count = bytes.len() / BLOCK_LEN;
        for (block, source) in blocks.iter_mut().zip(bytes.chunks_exact(BLOCK_LEN)) {
            block.copy_from_slice(source);
        }
        cipher.decrypt_blocks(&mut blocks[..count]);
        for (block, target) in blocks.iter_mut().zip(bytes.chunks_exact_mut(BLOCK_LEN)) {
            xor(block, chain);
            chain.copy_from_slice(target);
            target.copy_from_slice(block);
        }
    }
}
