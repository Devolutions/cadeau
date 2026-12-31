//! The functions of `libxpp`, with a single thread.

// The images live as long as the cases, and have the size given to the functions.
#![allow(clippy::undocumented_unsafe_blocks)]

use core::iter;

use crate::library::{Functions, Pack, Status, Steps, Words};
use crate::measure::{Case, Work};
use crate::pictures::Content;

/// The images start at a multiple of this.
const ALIGNMENT: usize = 64;
const SUCCESS: Status = 0;

/// The same memory for both libraries: where an image is can change the time.
struct Memory(Vec<u8>);

impl Memory {
    fn new(len: usize) -> Self {
        Self(vec![0; len + ALIGNMENT])
    }

    fn start(&mut self) -> *mut u8 {
        let offset = self.0.as_ptr().align_offset(ALIGNMENT);
        self.0[offset..].as_mut_ptr()
    }
}

#[derive(Clone, Copy)]
struct Images {
    width: u32,
    height: u32,
    /// The bytes of a row in BGRA.
    step: u32,
    /// A picture, with all values of alpha except 0.
    picture: *mut u8,
    /// Two equal images.
    equal: [*mut u8; 2],
    result: *mut u8,
    /// The size of the image, with 16 bits.
    words: Words,
    word_steps: Steps,
    /// The size of the image, with 8 bits.
    bytes: Pack,
    byte_steps: Steps,
    /// The last two planes have half the width and the height.
    half_steps: Steps,
}

struct Call<F>(F);

impl<F: Fn() -> Status> Work for Call<F> {
    fn run(&mut self, _step: usize) {
        assert_eq!((self.0)(), SUCCESS);
    }
}

type Join<P> = unsafe extern "C" fn(*const P, *const Steps, *mut u8, u32, u32, u32) -> Status;
type Split<P> = unsafe extern "C" fn(*const u8, u32, *const P, *const Steps, u32, u32) -> Status;
type Packed = unsafe extern "C" fn(*const u8, u32, *mut u8, u32, u32, u32) -> Status;
type Compare = unsafe extern "C" fn(*const u8, i32, *const u8, i32, i32, i32, *mut [i16; 4]) -> Status;

impl Images {
    fn split<P: Copy + 'static>(self, split: Split<P>, planes: P, steps: Steps) -> Box<dyn Work> {
        Box::new(Call(move || unsafe {
            split(self.picture, self.step, &planes, &steps, self.width, self.height)
        }))
    }

    fn join<P: Copy + 'static>(self, join: Join<P>, planes: P, steps: Steps) -> Box<dyn Work> {
        Box::new(Call(move || unsafe {
            join(&planes, &steps, self.result, self.step, self.width, self.height)
        }))
    }

    fn packed(self, function: Packed) -> Box<dyn Work> {
        Box::new(Call(move || unsafe {
            function(self.picture, self.step, self.result, self.step, self.width, self.height)
        }))
    }

    /// `values` is how many a row has.
    fn compare(self, compare: Compare, values: u32) -> Box<dyn Work> {
        let [width, height, step] = [values, self.height, self.step].map(signed);
        Box::new(Call(move || {
            let mut changed = [0; 4];
            unsafe { compare(self.equal[0], step, self.equal[1], step, width, height, &mut changed) }
        }))
    }

    /// Moves everything by some rows. The image has the same rows again and again, so it does not change.
    fn move_rows(self, library: &Functions, [from, to]: [i32; 2]) -> Option<Box<dyn Work>> {
        let move_rect = library.move_rect?;
        let [width, height, step] = [self.width, self.height, self.step].map(signed);
        let height = height - from.max(to);
        Some(Box::new(Call(move || unsafe {
            move_rect(self.equal[1], step, 0, to, width, height, 0, from)
        })))
    }

    fn calculate(self, function: unsafe extern "C" fn(i16, *mut i16, i32) -> Status, factor: i16) -> Box<dyn Work> {
        let count = signed(self.width * self.height);
        Box::new(Call(move || unsafe { function(factor, self.result.cast(), count) }))
    }
}

fn signed(value: u32) -> i32 {
    i32::try_from(value).expect("a small image")
}

/// The memory of the images of a size, that the cases use.
pub(crate) struct Buffers {
    size: (u32, u32),
    memories: Vec<Memory>,
}

impl Buffers {
    pub(crate) fn new(size: (u32, u32)) -> Self {
        let len = 4 * size.0 as usize * size.1 as usize;
        Self {
            size,
            // The planes of words take 6 bytes for each pixel, and the ones of bytes take 3.
            memories: [len, len, len, len, 2 * len, len].map(Memory::new).into(),
        }
    }

    fn images(&mut self, library: &Functions) -> Images {
        let (width, height) = self.size;
        let (columns, rows) = (width as usize, height as usize);
        let mut memories = self.memories.iter_mut().map(Memory::start);
        let mut next = || memories.next().expect("enough memories");
        let [picture, first, second, result, words, bytes] = [next(), next(), next(), next(), next(), next()];
        let len = columns * rows;
        #[allow(clippy::cast_ptr_alignment)] // All planes start at a multiple of 64 bytes, or of the size of a plane.
        let words = [0, 1, 2].map(|index| words.wrapping_add(index * 2 * len).cast::<i16>());
        let images = Images {
            width,
            height,
            step: 4 * width,
            picture,
            equal: [first, second],
            result,
            words,
            word_steps: [2 * width; 3],
            bytes: [0, 1, 2].map(|index| bytes.wrapping_add(index * len)),
            byte_steps: [width; 3],
            half_steps: [width, width / 2, width / 2],
        };

        let mut film = Content::Film.picture(columns, rows, 0);
        for (index, pixel) in film.chunks_exact_mut(4).enumerate() {
            pixel[3] = u8::try_from(index * 7 % 255 + 1).expect("at most 255");
        }
        // Repeats 8 rows, so that moving them changes nothing.
        let repeated: Vec<u8> = film[..8 * 4 * columns].iter().copied().cycle().take(4 * len).collect();
        for (image, pixels) in [(picture, &film), (first, &repeated), (second, &repeated)] {
            unsafe { image.copy_from_nonoverlapping(pixels.as_ptr(), pixels.len()) };
        }
        // Realistic planes to join.
        if let Some(split) = library.bgra_to_ycocg {
            images.split(split, images.words, images.word_steps).run(0);
        }
        if let Some(split) = library.bgra_to_ycbcr444 {
            images.split(split, images.bytes, images.byte_steps).run(0);
        }
        images
    }
}

/// The cases for a size. Without a limit, they are never reported.
pub(crate) fn cases<'a>(buffers: &'a mut Buffers, library: &Functions, limit: Option<f64>) -> Vec<Case<'a>> {
    type Start = fn(Images, &Functions) -> Option<Box<dyn Work>>;
    let starts: [(&str, Start); 18] = [
        ("BGRA to A710", |i, l| {
            Some(i.split(l.bgra_to_a710?, i.words, i.word_steps))
        }),
        ("BGRA to YCoCg", |i, l| {
            Some(i.split(l.bgra_to_ycocg?, i.words, i.word_steps))
        }),
        ("BGRA to YCoCg 4:2:0", |i, l| {
            Some(i.split(l.bgra_to_ycocg420?, i.bytes, i.half_steps))
        }),
        ("BGRA to YCbCr 4:2:0", |i, l| {
            Some(i.split(l.bgra_to_ycbcr420?, i.bytes, i.half_steps))
        }),
        ("BGRA to YCbCr 4:4:4", |i, l| {
            Some(i.split(l.bgra_to_ycbcr444?, i.bytes, i.byte_steps))
        }),
        ("A710 to BGRA", |i, l| {
            Some(i.join(l.a710_to_bgra?, i.words, i.word_steps))
        }),
        ("YCoCg to BGRA", |i, l| {
            Some(i.join(l.ycocg_to_bgra?, i.words, i.word_steps))
        }),
        ("YCoCg 4:2:0 to BGRA", |i, l| {
            Some(i.join(l.ycocg420_to_bgra?, i.bytes, i.half_steps))
        }),
        ("YCbCr 4:2:0 to BGRA", |i, l| {
            Some(i.join(l.ycbcr420_to_bgra?, i.bytes, i.half_steps))
        }),
        ("YCbCr 4:4:4 to BGRA", |i, l| {
            Some(i.join(l.ycbcr444_to_bgra?, i.bytes, i.byte_steps))
        }),
        ("multiply by alpha", |i, l| Some(i.packed(l.multiply_alpha?))),
        ("divide by alpha", |i, l| Some(i.packed(l.unmultiply_alpha?))),
        ("copy", |i, l| {
            let copy = l.copy?;
            let [width, height, step] = [i.width, i.height, i.step].map(signed);
            Some(Box::new(Call(move || unsafe {
                copy(i.result, step, 0, 0, width, height, i.picture, step, 0, 0)
            })))
        }),
        ("move up", |i, l| i.move_rows(l, [8, 0])),
        ("move down", |i, l| i.move_rows(l, [0, 8])),
        ("compare pixels", |i, l| Some(i.compare(l.compare32?, i.width))),
        ("compare bytes", |i, l| Some(i.compare(l.compare8?, i.step))),
        ("divide by 7", |i, l| Some(i.calculate(l.divide?, 7))),
    ];
    let (width, height) = buffers.size;
    let images = buffers.images(library);
    iter::zip(starts, iter::repeat(images))
        .map(|((name, start), images)| Case {
            name: format!("{name}, {width}x{height}"),
            limit,
            steps: 4,
            is_repeatable: true,
            start: Box::new(move |library| start(images, library)),
        })
        .collect()
}
