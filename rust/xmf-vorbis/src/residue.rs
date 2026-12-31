//! Residue: what is left of the spectrum when it is divided by the floor.

use crate::bits::BitReader;
use crate::codebook::Codebook;
use crate::HeaderError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    /// The values of a vector are far from each other.
    Spread,
    /// The values of a vector are together.
    Together,
    /// As `Together`, with the values of all channels in turn.
    Interleaved,
}

const PASSES: usize = 8;

#[derive(Clone, Debug)]
pub(crate) struct Residue {
    layout: Layout,
    begin: usize,
    end: usize,
    partition_size: usize,
    /// Codebook that gives the classes of several partitions.
    class_book: usize,
    /// Partitions for each entry of this codebook.
    partitions_per_entry: usize,
    /// For each class, the codebook of each pass.
    classes: Vec<[Option<usize>; PASSES]>,
    /// Passes that at least one class has.
    passes: usize,
    /// Entries of `class_book` that are valid.
    entry_count: usize,
}

/// Memory for the classes of the partitions, to not allocate it each time.
pub(crate) type Classes = Vec<u8>;

impl Residue {
    pub(crate) fn parse(reader: &mut BitReader<'_>, books: &[Codebook]) -> Result<Self, HeaderError> {
        Self::try_parse(reader, books).ok_or(HeaderError::Invalid)
    }

    fn try_parse(reader: &mut BitReader<'_>, books: &[Codebook]) -> Option<Self> {
        let layout = match reader.read(16)? {
            0 => Layout::Spread,
            1 => Layout::Together,
            2 => Layout::Interleaved,
            _ => return None,
        };
        let begin = reader.read_usize(24)?;
        let end = reader.read_usize(24)?;
        let partition_size = reader.read_usize(24)? + 1;
        let class_count = reader.read_usize(6)? + 1;
        let class_book = reader.read_usize(8)?;

        let read_passes = |_| {
            let low = reader.read(3)?;
            let high = if reader.read_flag()? { reader.read(5)? } else { 0 };
            Some(high << 3 | low)
        };
        let passes: Vec<u32> = (0..class_count).map(read_passes).collect::<Option<_>>()?;
        let mut classes = vec![[None; PASSES]; class_count];
        for (class, passes) in classes.iter_mut().zip(&passes) {
            for (i, book) in class.iter_mut().enumerate() {
                if passes >> i & 1 != 0 {
                    let index = reader.read_usize(8)?;
                    let used = books.get(index)?;
                    if !used.has_vectors() || used.dimensions() == 0 {
                        return None;
                    }
                    *book = Some(index).filter(|_| !used.is_empty());
                }
            }
        }

        let book = books.get(class_book)?;
        let partitions_per_entry = book.dimensions();
        if partitions_per_entry == 0 {
            return None;
        }
        // Some old encoders have a codebook with more entries than needed.
        let mut entry_count = 1usize;
        if class_count > 1 {
            for _ in 0..partitions_per_entry {
                entry_count = entry_count
                    .checked_mul(class_count)
                    .filter(|&count| count <= book.entry_count())?;
            }
        } else if book.entry_count() == 0 {
            return None;
        }
        Some(Self {
            layout,
            begin,
            end,
            partition_size,
            class_book,
            partitions_per_entry,
            classes,
            passes: passes
                .iter()
                .fold(0, |all, passes| all | passes)
                .checked_ilog2()
                .map_or(0, |last| last as usize + 1),
            entry_count,
        })
    }

    /// Whether [`read`](Self::read) needs all channels in one.
    pub(crate) fn is_interleaved(&self) -> bool {
        self.layout == Layout::Interleaved
    }

    /// The end of what [`read`](Self::read) changes in channels of `len` values.
    pub(crate) fn end(&self, len: usize) -> usize {
        self.end.min(len)
    }

    /// Reads the values and adds them to `channels`, which have the same length. The end of the packet is not an error: the last
    /// values are then missing. `interleaved` is the number of channels that are together in the only one of `channels`, or 1.
    pub(crate) fn read(
        &self,
        reader: &mut BitReader<'_>,
        books: &[Codebook],
        channels: &mut [&mut [f32]],
        interleaved: usize,
        classes: &mut Classes,
    ) {
        let Some(len) = channels.first().map(|channel| channel.len()) else {
            return;
        };
        let partition_count = self.end(len).saturating_sub(self.begin) / self.partition_size;
        classes.clear();
        classes.resize(partition_count * channels.len(), 0);
        // This does nothing at the end of the packet.
        let _ = self.try_read(reader, books, channels, interleaved, classes, partition_count);
    }

    fn try_read(
        &self,
        reader: &mut BitReader<'_>,
        books: &[Codebook],
        channels: &mut [&mut [f32]],
        interleaved: usize,
        classes: &mut [u8],
        partition_count: usize,
    ) -> Option<()> {
        let class_book = &books[self.class_book];
        for pass in 0..self.passes {
            for first in (0..partition_count).step_by(self.partitions_per_entry) {
                let last = (first + self.partitions_per_entry).min(partition_count);
                if pass == 0 {
                    for classes in classes.chunks_exact_mut(partition_count) {
                        let entry = class_book.read_entry(reader)? as usize;
                        if entry >= self.entry_count {
                            return None;
                        }
                        self.split_entry(entry, &mut classes[first..last]);
                    }
                }
                for partition in first..last {
                    let start = self.begin + partition * self.partition_size;
                    // The first value of a partition is always for the first channel, as in libvorbis.
                    let start = start / interleaved * interleaved;
                    let end = self.begin + (partition + 1) * self.partition_size;
                    let end = end / interleaved * interleaved;
                    for (channel, classes) in channels.iter_mut().zip(classes.chunks_exact(partition_count)) {
                        if let Some(book) = self.classes[usize::from(classes[partition])][pass] {
                            let out = &mut channel[start..end];
                            if self.layout == Layout::Spread {
                                add_spread(&books[book], reader, out)?;
                            } else {
                                books[book].add_vectors(reader, out)?;
                            }
                        }
                    }
                }
            }
        }
        Some(())
    }

    /// Finds the classes that an entry stands for. `classes` can be shorter than an entry.
    fn split_entry(&self, mut entry: usize, classes: &mut [u8]) {
        let missing = self.partitions_per_entry - classes.len();
        for _ in 0..missing.min(24) {
            entry /= self.classes.len(); // It is 0 after 24 times, at most.
        }
        for class in classes.iter_mut().rev() {
            *class = (entry % self.classes.len()) as u8;
            entry /= self.classes.len();
        }
    }
}

/// Adds vectors whose values are as far from each other as there are vectors.
fn add_spread(book: &Codebook, reader: &mut BitReader<'_>, out: &mut [f32]) -> Option<()> {
    let count = out.len() / book.dimensions();
    // Nothing changes if one of the vectors is missing, as in libvorbis.
    let start = reader.clone();
    for _ in 0..count {
        book.read_vector(reader)?;
    }
    *reader = start;
    for i in 0..count {
        for (out, value) in out[i..].iter_mut().step_by(count).zip(book.read_vector(reader)?) {
            *out += value;
        }
    }
    Some(())
}
