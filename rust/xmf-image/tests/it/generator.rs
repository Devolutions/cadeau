//! Generates PNG files and the pixels expected from them, independently of the `png` crate.

/// Small deterministic generator (xorshift64*).
pub(crate) struct Random(u64);

impl Random {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(2).wrapping_add(1))
    }

    pub(crate) fn next(&mut self) -> u32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        u32::try_from(self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32).expect("32 bits are left")
    }

    pub(crate) fn below(&mut self, bound: u32) -> u32 {
        self.next() % bound
    }

    pub(crate) fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next().to_le_bytes()[0]).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Color {
    Gray,
    Rgb,
    Indexed,
    GrayAlpha,
    Rgba,
}

impl Color {
    fn code(self) -> u8 {
        match self {
            Self::Gray => 0,
            Self::Rgb => 2,
            Self::Indexed => 3,
            Self::GrayAlpha => 4,
            Self::Rgba => 6,
        }
    }

    fn channels(self) -> usize {
        match self {
            Self::Gray | Self::Indexed => 1,
            Self::GrayAlpha => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }
}

/// Every combination allowed by the PNG specification.
pub(crate) const COLORS_AND_DEPTHS: [(Color, u8); 15] = [
    (Color::Gray, 1),
    (Color::Gray, 2),
    (Color::Gray, 4),
    (Color::Gray, 8),
    (Color::Gray, 16),
    (Color::Rgb, 8),
    (Color::Rgb, 16),
    (Color::Indexed, 1),
    (Color::Indexed, 2),
    (Color::Indexed, 4),
    (Color::Indexed, 8),
    (Color::GrayAlpha, 8),
    (Color::GrayAlpha, 16),
    (Color::Rgba, 8),
    (Color::Rgba, 16),
];

#[derive(Debug, Clone, Copy)]
pub(crate) struct Spec {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) color: Color,
    pub(crate) depth: u8,
    pub(crate) interlaced: bool,
    /// Whether there is a `tRNS` chunk. Ignored for the colors with an alpha channel.
    pub(crate) transparency: bool,
    /// Whether there is an `sRGB` chunk.
    pub(crate) srgb: bool,
}

pub(crate) struct Generated {
    pub(crate) file: Vec<u8>,
    pub(crate) bgra: Vec<u8>,
}

impl Spec {
    pub(crate) fn generate(&self, random: &mut Random) -> Generated {
        let channels = self.color.channels();
        let bound = 1 << self.depth;
        let samples: Vec<u16> = (0..self.width * self.height * channels)
            .map(|_| u16::try_from(random.below(bound)).expect("at most 16 bits"))
            .collect();
        let pixels: Vec<&[u16]> = samples.chunks(channels).collect();

        // As many entries as there are values, so that every index is valid.
        let palette: Vec<[u8; 3]> = if self.color == Color::Indexed {
            (0..bound)
                .map(|_| [random.next(), random.next(), random.next()].map(|value| value.to_le_bytes()[0]))
                .collect()
        } else {
            Vec::new()
        };

        // The first pixel gives the transparent color, so that at least one matches. The alpha of a palette may be
        // shorter than the palette, whose last entries are then opaque.
        let transparent = self.transparency.then(|| pixels[0].to_vec());
        let palette_alpha = random.bytes(if self.transparency {
            palette.len().div_ceil(2)
        } else {
            0
        });

        let to_8_bits = |sample: u16| {
            let max = (1u32 << self.depth) - 1;
            u8::try_from((u32::from(sample) * 255 + max / 2) / max).expect("scaled to 8 bits")
        };
        let bgra = pixels
            .iter()
            .flat_map(|&pixel| {
                let color_key_alpha = if transparent.as_deref() == Some(pixel) { 0 } else { 255 };
                match (self.color, pixel) {
                    (Color::Gray, &[gray]) => {
                        let gray = to_8_bits(gray);
                        [gray, gray, gray, color_key_alpha]
                    }
                    (Color::GrayAlpha, &[gray, alpha]) => {
                        let gray = to_8_bits(gray);
                        [gray, gray, gray, to_8_bits(alpha)]
                    }
                    (Color::Rgb, &[r, g, b]) => [to_8_bits(b), to_8_bits(g), to_8_bits(r), color_key_alpha],
                    (Color::Rgba, &[r, g, b, a]) => [to_8_bits(b), to_8_bits(g), to_8_bits(r), to_8_bits(a)],
                    (Color::Indexed, &[index]) => {
                        let [r, g, b] = palette[usize::from(index)];
                        [b, g, r, palette_alpha.get(usize::from(index)).copied().unwrap_or(255)]
                    }
                    _ => unreachable!("unexpected number of channels"),
                }
            })
            .collect();

        let mut chunks = vec![Chunk::new(b"IHDR", self.header())];
        if self.srgb {
            chunks.push(Chunk::new(b"sRGB", vec![0]));
        }
        if self.color == Color::Indexed {
            chunks.push(Chunk::new(b"PLTE", palette.concat()));
        }
        match (self.color, &transparent) {
            (Color::Indexed, Some(_)) => chunks.push(Chunk::new(b"tRNS", palette_alpha)),
            (Color::Gray | Color::Rgb, Some(key)) => {
                let key = key.iter().flat_map(|sample| sample.to_be_bytes()).collect();
                chunks.push(Chunk::new(b"tRNS", key));
            }
            _ => {}
        }
        chunks.push(Chunk::new(b"IDAT", zlib_stored(&self.scanlines(&pixels))));
        chunks.push(Chunk::new(b"IEND", Vec::new()));

        Generated {
            file: write_png(&chunks),
            bgra,
        }
    }

    fn header(&self) -> Vec<u8> {
        let dimension = |value: usize| u32::try_from(value).expect("small dimension").to_be_bytes();
        let mut header = Vec::new();
        header.extend_from_slice(&dimension(self.width));
        header.extend_from_slice(&dimension(self.height));
        header.extend_from_slice(&[self.depth, self.color.code(), 0, 0, u8::from(self.interlaced)]);
        header
    }

    /// Returns the rows of every pass, unfiltered and packed.
    fn scanlines(&self, pixels: &[&[u16]]) -> Vec<u8> {
        // First column, first row, distance between columns, distance between rows.
        const ADAM7: [[usize; 4]; 7] = [
            [0, 0, 8, 8],
            [4, 0, 8, 8],
            [0, 4, 4, 8],
            [2, 0, 4, 4],
            [0, 2, 2, 4],
            [1, 0, 2, 2],
            [0, 1, 1, 2],
        ];
        let passes = if self.interlaced { &ADAM7[..] } else { &[[0, 0, 1, 1]] };

        let mut scanlines = Vec::new();
        for &[x0, y0, dx, dy] in passes {
            if x0 >= self.width {
                continue; // An empty pass has no filter bytes either.
            }
            for y in (y0..self.height).step_by(dy) {
                let mut bits = Vec::new();
                for x in (x0..self.width).step_by(dx) {
                    for &sample in pixels[y * self.width + x] {
                        bits.extend((0..self.depth).rev().map(|bit| sample >> bit & 1 == 1));
                    }
                }
                scanlines.push(0); // No filter.
                scanlines.extend(bits.chunks(8).map(|byte| {
                    byte.iter()
                        .enumerate()
                        .fold(0, |value, (index, &bit)| value | u8::from(bit) << (7 - index))
                }));
            }
        }
        scanlines
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Chunk {
    pub(crate) kind: [u8; 4],
    pub(crate) data: Vec<u8>,
}

impl Chunk {
    pub(crate) fn new(kind: &[u8; 4], data: Vec<u8>) -> Self {
        Self { kind: *kind, data }
    }
}

pub(crate) const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Writes a file with valid checksums, whatever the content of the chunks.
pub(crate) fn write_png(chunks: &[Chunk]) -> Vec<u8> {
    let mut file = PNG_SIGNATURE.to_vec();
    for Chunk { kind, data } in chunks {
        let body = [kind.as_slice(), data].concat();
        file.extend_from_slice(&u32::try_from(data.len()).expect("small chunk").to_be_bytes());
        file.extend_from_slice(&body);
        file.extend_from_slice(&crc32(&body).to_be_bytes());
    }
    file
}

/// Splits a valid file into its chunks.
pub(crate) fn read_chunks(file: &[u8]) -> Vec<Chunk> {
    let mut rest = file.strip_prefix(PNG_SIGNATURE).expect("PNG signature");
    let mut chunks = Vec::new();
    while !rest.is_empty() {
        let len = u32::from_be_bytes(rest[..4].try_into().expect("4 bytes")) as usize;
        chunks.push(Chunk {
            kind: rest[4..8].try_into().expect("4 bytes"),
            data: rest[8..8 + len].to_vec(),
        });
        rest = &rest[12 + len..];
    }
    chunks
}

/// Wraps data in a zlib stream without compressing it.
pub(crate) fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut stream = vec![0x78, 0x01];
    let mut blocks = data.chunks(0xFFFF).peekable();
    while let Some(block) = blocks.next() {
        let len = u16::try_from(block.len()).expect("blocks fit in 16 bits");
        stream.push(u8::from(blocks.peek().is_none()));
        stream.extend_from_slice(&len.to_le_bytes());
        stream.extend_from_slice(&(!len).to_le_bytes());
        stream.extend_from_slice(block);
    }
    stream.extend_from_slice(&adler32(data).to_be_bytes());
    stream
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(u32::MAX, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            (crc >> 1) ^ if crc & 1 == 1 { 0xEDB8_8320 } else { 0 }
        })
    })
}

fn adler32(data: &[u8]) -> u32 {
    let (a, b) = data.iter().fold((1, 0), |(a, b), &byte| {
        let a = (a + u32::from(byte)) % 65_521;
        (a, (b + a) % 65_521)
    });
    b << 16 | a
}
