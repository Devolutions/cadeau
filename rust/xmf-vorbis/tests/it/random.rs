//! Makes streams with random settings and random sound, to reach what no encoder writes.

use crate::media::Stream;

/// Random numbers that are always the same.
pub(crate) struct Random(pub(crate) u64);

impl Random {
    pub(crate) fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 32) as u32
    }

    pub(crate) fn below(&mut self, end: u32) -> u32 {
        ((u64::from(self.next()) * u64::from(end)) >> 32) as u32
    }

    fn between(&mut self, first: u32, last: u32) -> u32 {
        first + self.below(last - first + 1)
    }

    pub(crate) fn one_in(&mut self, count: u32) -> bool {
        self.below(count) == 0
    }

    /// Changes some bytes, or the length.
    pub(crate) fn damage(&mut self, data: &mut Vec<u8>) {
        if self.one_in(4) {
            data.truncate(self.below(data.len() as u32 + 1) as usize);
        }
        for _ in 0..self.below(4) {
            if !data.is_empty() {
                let at = self.below(data.len() as u32) as usize;
                data[at] = self.next() as u8;
            }
        }
    }
}

#[derive(Default)]
struct BitWriter {
    data: Vec<u8>,
    len: usize,
}

impl BitWriter {
    fn write(&mut self, value: u32, bits: u32) {
        for i in 0..bits {
            if self.len % 8 == 0 {
                self.data.push(0);
            }
            self.data[self.len / 8] |= ((value >> i & 1) as u8) << (self.len % 8);
            self.len += 1;
        }
    }
}

fn header(kind: u8) -> BitWriter {
    let mut writer = BitWriter::default();
    for byte in [kind].into_iter().chain(*b"vorbis") {
        writer.write(byte.into(), 8);
    }
    writer
}

fn bit_width(value: u32) -> u32 {
    u32::BITS - value.leading_zeros()
}

struct Book {
    dimensions: u32,
    entries: u32,
    has_vectors: bool,
}

/// The lengths of `count` codes that cover everything.
fn code_lengths(random: &mut Random, count: u32) -> Vec<u32> {
    if count == 1 {
        return vec![1];
    }
    let mut lengths = vec![0];
    // Splits recent codes more often, to have some long ones.
    let is_deep = random.one_in(4);
    while lengths.len() < count as usize {
        let len = lengths.len() as u32;
        let is_recent = is_deep && !random.one_in(4);
        let at = if is_recent {
            len - 1 - random.below(len.min(3))
        } else {
            random.below(len)
        };
        let length = lengths[at as usize] + 1;
        if length <= 32 {
            lengths[at as usize] = length;
            lengths.push(length);
        }
    }
    lengths
}

fn float(random: &mut Random) -> u32 {
    let sign = random.below(2) << 31;
    let exponent = if random.one_in(60) {
        random.below(1024)
    } else {
        random.between(780, 789)
    };
    sign | exponent << 21 | random.below(200)
}

fn write_book(random: &mut Random, writer: &mut BitWriter, dimensions: u32, entries: u32, has_vectors: bool) -> Book {
    writer.write(0x56_4342, 24);
    writer.write(dimensions, 16);
    writer.write(entries, 24);

    let used = if random.one_in(3) {
        random.between(entries.min(1), entries)
    } else {
        entries
    };
    let mut lengths = if used == 0 || random.one_in(100) {
        vec![]
    } else {
        code_lengths(random, used)
    };
    if lengths.len() == entries as usize && random.one_in(3) {
        lengths.sort_unstable();
        writer.write(1, 1);
        writer.write(lengths[0] - 1, 5);
        let mut left = entries;
        for length in lengths[0].. {
            let same = lengths.iter().filter(|&&l| l == length).count() as u32;
            writer.write(same, bit_width(left));
            left -= same;
            if left == 0 {
                break;
            }
        }
    } else {
        writer.write(0, 1);
        let is_sparse = lengths.len() < entries as usize || random.one_in(3);
        lengths.resize(entries as usize, 0);
        for i in (1..lengths.len()).rev() {
            lengths.swap(i, random.below(i as u32 + 1) as usize);
        }
        writer.write(is_sparse.into(), 1);
        for length in lengths {
            if is_sparse {
                writer.write((length > 0).into(), 1);
            }
            if length > 0 {
                writer.write(length - 1, 5);
            }
        }
    }

    let kind = if has_vectors { random.between(1, 2) } else { 0 };
    writer.write(kind, 4);
    if has_vectors {
        writer.write(float(random), 32);
        writer.write(float(random), 32);
        let bits = if random.one_in(5) {
            random.between(1, 16)
        } else {
            random.between(1, 5)
        };
        writer.write(bits - 1, 4);
        writer.write(random.one_in(4).into(), 1);
        let count = if kind == 1 {
            (1..)
                .take_while(|side: &u32| side.checked_pow(dimensions).is_some_and(|all| all <= entries))
                .count() as u32
        } else {
            entries * dimensions
        };
        for _ in 0..count {
            writer.write(random.next(), bits);
        }
    }
    Book {
        dimensions,
        entries,
        has_vectors,
    }
}

fn write_floor0(random: &mut Random, writer: &mut BitWriter, books: &[Book]) {
    writer.write(0, 16);
    writer.write(random.between(1, 40), 8);
    writer.write(random.between(4000, 48000), 16);
    let map_size = if random.one_in(5) {
        random.between(1, 65535)
    } else {
        random.between(64, 512)
    };
    writer.write(map_size, 16);
    writer.write(random.between(0, 30), 6);
    writer.write(random.between(0, 255), 8);
    let count = random.between(1, 4);
    writer.write(count - 1, 4);
    for _ in 0..count {
        writer.write(pick_vectors(random, books), 8);
    }
}

fn pick_vectors(random: &mut Random, books: &[Book]) -> u32 {
    loop {
        let index = random.below(books.len() as u32);
        if books[index as usize].has_vectors {
            return index;
        }
    }
}

fn write_floor1(random: &mut Random, writer: &mut BitWriter, books: &[Book]) {
    let book_count = books.len() as u32;
    writer.write(1, 16);
    let partitions: Vec<u32> = (0..random.between(0, 10)).map(|_| random.below(5)).collect();
    writer.write(partitions.len() as u32, 5);
    for &class in &partitions {
        writer.write(class, 4);
    }
    let class_count = partitions.iter().max().map_or(0, |last| last + 1);
    let mut dimensions = Vec::new();
    for _ in 0..class_count {
        let size = random.between(1, 6);
        dimensions.push(size);
        writer.write(size - 1, 3);
        let selector_bits = random.below(4);
        writer.write(selector_bits, 2);
        if selector_bits > 0 {
            writer.write(random.below(book_count), 8);
        }
        for _ in 0..1 << selector_bits {
            writer.write(
                if random.one_in(8) {
                    0
                } else {
                    random.between(1, book_count)
                },
                8,
            );
        }
    }
    writer.write(random.below(4), 2);
    let point_count = partitions.iter().map(|&class| dimensions[class as usize]).sum::<u32>();
    let bits = random.between(bit_width(point_count + 1).max(5), 13);
    writer.write(bits, 4);
    let mut used = vec![0];
    while used.len() <= point_count as usize {
        let x = random.below(1 << bits);
        if !used.contains(&x) {
            used.push(x);
            writer.write(x, bits);
        }
    }
}

fn write_residue(random: &mut Random, writer: &mut BitWriter, books: &[Book], half_block: u32) {
    writer.write(random.below(3), 16);
    let begin = if random.one_in(2) { 0 } else { random.below(200) };
    writer.write(begin, 24);
    let end = if random.one_in(4) {
        random.below(half_block * 2)
    } else {
        half_block * 8
    };
    writer.write(end, 24);
    let partition_size = if random.one_in(3) {
        random.between(1, 70)
    } else {
        8 << random.below(4)
    };
    writer.write(partition_size - 1, 24);

    // A codebook for the classes, and the classes that it can have.
    let (index, class_count) = loop {
        let index = random.below(books.len() as u32);
        let book = &books[index as usize];
        let has_room = |count: &u32| {
            count
                .checked_pow(book.dimensions)
                .is_some_and(|all| all <= book.entries)
        };
        let most = (1..=64).take_while(has_room).count() as u32;
        if most > 1 || (most == 1 && random.one_in(20)) {
            break (index, random.between(1, most));
        }
    };
    writer.write(class_count - 1, 6);
    writer.write(index, 8);
    let passes: Vec<u32> = (0..class_count)
        .map(|_| {
            if random.one_in(6) {
                random.below(256)
            } else {
                random.below(8)
            }
        })
        .collect();
    for &passes in &passes {
        writer.write(passes & 7, 3);
        writer.write((passes >> 3 != 0).into(), 1);
        if passes >> 3 != 0 {
            writer.write(passes >> 3, 5);
        }
    }
    for _ in 0..passes.iter().map(|passes| passes.count_ones()).sum() {
        writer.write(pick_vectors(random, books), 8);
    }
}

/// Makes a stream that is valid, except that some packets end too early.
pub(crate) fn stream(random: &mut Random, packet_count: u32) -> Stream {
    let channels = if random.one_in(2) { 2 } else { random.between(1, 8) };
    let mut blocks = [random.between(6, 13), random.between(6, 13)];
    blocks.sort_unstable();
    let mut identification = header(1);
    identification.write(0, 32);
    identification.write(channels, 8);
    identification.write(random.between(1, 192_000), 32);
    for _ in 0..3 {
        identification.write(random.next(), 32);
    }
    identification.write(blocks[0], 4);
    identification.write(blocks[1], 4);
    identification.write(1, 1);

    let mut comment = header(3);
    comment.write(0, 32);
    comment.write(0, 32);
    comment.write(1, 1);

    let mut setup = header(5);
    let book_count = random.between(4, 20);
    setup.write(book_count - 1, 8);
    let mut books = Vec::new();
    for i in 0..book_count {
        let writer = &mut setup;
        let book = match i {
            0 => write_book(random, writer, 2, 16, true),
            1 => write_book(random, writer, 2, 81, false),
            _ => {
                let dimensions = if random.one_in(3) {
                    random.between(1, 17)
                } else {
                    1 << random.below(4)
                };
                let entries = if random.one_in(8) {
                    random.between(1, 3000)
                } else {
                    random.between(1, 200)
                };
                let has_vectors = !random.one_in(3);
                write_book(random, writer, dimensions, entries, has_vectors)
            }
        };
        books.push(book);
    }
    setup.write(0, 6);
    setup.write(0, 16);

    let floor_count = random.between(1, 3);
    setup.write(floor_count - 1, 6);
    for _ in 0..floor_count {
        if random.one_in(4) {
            write_floor0(random, &mut setup, &books);
        } else {
            write_floor1(random, &mut setup, &books);
        }
    }
    let residue_count = random.between(1, 3);
    setup.write(residue_count - 1, 6);
    for _ in 0..residue_count {
        let block = blocks[random.below(2) as usize];
        write_residue(random, &mut setup, &books, 1 << (block - 1));
    }

    let mapping_count = random.between(1, 3);
    setup.write(mapping_count - 1, 6);
    for _ in 0..mapping_count {
        setup.write(0, 16);
        let submap_count = if random.one_in(2) { 1 } else { random.between(1, 4) };
        setup.write((submap_count > 1).into(), 1);
        if submap_count > 1 {
            setup.write(submap_count - 1, 4);
        }
        let coupling_count = if channels == 1 { 0 } else { random.below(channels + 1) };
        setup.write((coupling_count > 0).into(), 1);
        if coupling_count > 0 {
            setup.write(coupling_count - 1, 8);
        }
        for _ in 0..coupling_count {
            let magnitude = random.below(channels);
            let angle = (magnitude + random.between(1, channels - 1)) % channels;
            setup.write(magnitude, bit_width(channels - 1));
            setup.write(angle, bit_width(channels - 1));
        }
        setup.write(0, 2);
        if submap_count > 1 {
            for _ in 0..channels {
                setup.write(random.below(submap_count), 4);
            }
        }
        for _ in 0..submap_count {
            setup.write(random.next(), 8);
            setup.write(random.below(floor_count), 8);
            setup.write(random.below(residue_count), 8);
        }
    }
    let mode_count = random.between(1, 6);
    setup.write(mode_count - 1, 6);
    for _ in 0..mode_count {
        setup.write(random.below(2), 1);
        setup.write(0, 32);
        setup.write(random.below(mapping_count), 8);
    }
    setup.write(1, 1);

    let mut packet = || {
        let len = if random.one_in(4) {
            random.between(1, 60)
        } else {
            random.between(60, 4000)
        };
        let mut packet: Vec<u8> = (0..len).map(|_| random.next() as u8).collect();
        packet[0] &= !1;
        // The highest bits of the mode can be too large.
        if !random.one_in(20) {
            packet[0] &= !8;
        }
        packet
    };
    Stream {
        packets: (0..packet_count).map(|_| packet()).collect(),
        headers: [identification.data, comment.data, setup.data],
    }
}
