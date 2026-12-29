//! Compares the tiles of two images.
//!
//! `xmf-xpp` has a safe version, for images of any kind. This one is faster for small images, because the distance between
//! the rows is all that the compiler has to keep for them.

#![allow(clippy::inline_always)] // The callers have the instructions for the vectors, and a call would do without them.

use bytemuck::cast;
use wide::u8x16;
use xmf_xpp::rows::Tiles;
use xpp_ffi_rows::Rows;

use crate::uncached::load_ahead;
#[cfg(target_arch = "x86_64")]
use crate::vectors::Bytes32;
use crate::vectors::{Instructions, Vector};

const VECTOR: usize = 16;
/// Bytes in a row of a tile, and rows of a tile, except at the edges of the image.
const WIDTH: usize = 64;
const HEIGHT: usize = 16;

/// The address of a part of a row in each image, and the distance to the next row.
#[derive(Clone, Copy)]
struct Part {
    data: [*const u8; 2],
    steps: [isize; 2],
}

/// Finds the first and last tiles that have a difference.
///
/// `AHEAD` is how many bytes after each tile the processor is asked to load, or 0.
///
/// # Safety
///
/// The images must be readable, with rows of at least [`WIDTH`] bytes. The tiles must be inside of both.
#[inline]
pub(crate) unsafe fn changed_tiles<const AHEAD: usize>(
    images: [Rows<u8>; 2],
    tiles: Tiles,
    instructions: Instructions,
) -> Option<(usize, usize)> {
    match instructions {
        // SAFETY: Same contract.
        Instructions::Common => unsafe { changed_tiles_common::<AHEAD>(images, tiles) },
        #[cfg(target_arch = "x86_64")]
        // SAFETY: Same contract, and the processor has these instructions.
        Instructions::Avx2(_) => unsafe { changed_tiles_avx2::<AHEAD>(images, tiles) },
    }
}

/// # Safety
///
/// Same as [`changed_tiles`].
#[inline(never)]
unsafe fn changed_tiles_common<const AHEAD: usize>(images: [Rows<u8>; 2], tiles: Tiles) -> Option<(usize, usize)> {
    // SAFETY: Same contract.
    unsafe { changed_tiles_with::<u8x16, AHEAD>(images, tiles) }
}

/// Does the same with vectors of 32 bytes.
///
/// # Safety
///
/// Same as [`changed_tiles`], and the processor must have AVX2.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn changed_tiles_avx2<const AHEAD: usize>(images: [Rows<u8>; 2], tiles: Tiles) -> Option<(usize, usize)> {
    // SAFETY: Same contract.
    unsafe { changed_tiles_with::<Bytes32, AHEAD>(images, tiles) }
}

/// Does the same as [`changed_tiles`]. It becomes a part of its caller, which has the instructions.
///
/// # Safety
///
/// Same as [`changed_tiles`], and the processor must have the instructions of `V`.
#[inline(always)]
unsafe fn changed_tiles_with<V: Vector, const AHEAD: usize>(
    images: [Rows<u8>; 2],
    Tiles { columns, rows }: Tiles,
) -> Option<(usize, usize)> {
    let height = rows.len();
    let data = images.map(|image| image.address(rows.start).cast_const());
    let steps = images.map(Rows::step);
    let width = images[0].row_len();
    let part_at = |column: usize| Part {
        data: data.map(|data| data.wrapping_add(column * WIDTH)),
        steps,
    };
    // The last tile of the image can have less than the whole width.
    let whole_end = columns.end.min(width / WIDTH);
    let last = columns.end - 1;
    let last_differs = || {
        // SAFETY: Same contract. The rows are not shorter than a tile, so there are others before this one.
        last >= whole_end && unsafe { narrow_part_differs(part_at(last), width - last * WIDTH, height) }
    };

    let mut first = columns.start;
    loop {
        if first >= whole_end {
            return last_differs().then_some((last, last));
        }
        // SAFETY: Same contract.
        if unsafe { tile_differs::<V, AHEAD>(part_at(first), height) } {
            break;
        }
        first += 1;
    }
    if last_differs() {
        return Some((first, last));
    }
    for column in (first + 1..whole_end).rev() {
        // SAFETY: Same contract.
        if unsafe { tile_differs::<V, AHEAD>(part_at(column), height) } {
            return Some((first, column));
        }
    }
    Some((first, first))
}

/// Tells whether a tile of [`WIDTH`] bytes differs.
///
/// # Safety
///
/// Its rows must be readable, and the processor must have the instructions of `V`.
#[inline(always)]
unsafe fn tile_differs<V: Vector, const AHEAD: usize>(mut part: Part, height: usize) -> bool {
    // With a constant number of rows, there is no loop. The first rows are enough for most of the tiles that differ.
    if height == HEIGHT {
        // SAFETY: The tile has these rows.
        return unsafe { rows_differ::<V, 4, AHEAD>(&mut part) } || unsafe { rows_differ::<V, 12, AHEAD>(&mut part) };
    }
    for _ in 0..height / 4 {
        // SAFETY: Same as above.
        if unsafe { rows_differ::<V, 4, AHEAD>(&mut part) } {
            return true;
        }
    }
    for _ in 0..height % 4 {
        // SAFETY: Same as above.
        if unsafe { rows_differ::<V, 1, AHEAD>(&mut part) } {
            return true;
        }
    }
    false
}

/// Compares `N` rows of [`WIDTH`] bytes, and moves to the next ones.
///
/// # Safety
///
/// These rows must be readable, and the processor must have the instructions of `V`.
#[inline(always)]
unsafe fn rows_differ<V: Vector, const N: usize, const AHEAD: usize>(part: &mut Part) -> bool {
    // SAFETY: The processor has these instructions.
    let mut bits = unsafe { V::zero() };
    for _ in 0..N {
        if AHEAD > 0 {
            part.data.into_iter().for_each(|data| load_ahead(data, WIDTH, AHEAD));
        }
        for start in (0..WIDTH).step_by(V::LEN) {
            let [first, second] = part.data;
            // SAFETY: Same contract.
            let first = unsafe { V::load(first.wrapping_add(start)) };
            // SAFETY: Same contract.
            let second = unsafe { V::load(second.wrapping_add(start)) };
            // SAFETY: The processor has these instructions.
            bits = unsafe { bits.add_difference(first, second) };
        }
        part.data = next_row(*part);
    }
    // SAFETY: The processor has these instructions.
    unsafe { bits.has_bits() }
}

/// Compares the end of some rows, less than [`WIDTH`] bytes.
///
/// # Safety
///
/// These bytes must be readable, and [`VECTOR`] bytes before their end too.
#[inline(never)]
unsafe fn narrow_part_differs(mut part: Part, width: usize, height: usize) -> bool {
    /// From an offset of up to a vector, this has a mask that keeps as many bytes, the last ones.
    const MASKS: [u8; 2 * VECTOR] = {
        let mut masks = [0; 2 * VECTOR];
        let mut index = VECTOR;
        while index < masks.len() {
            masks[index] = u8::MAX;
            index += 1;
        }
        masks
    };

    let mut mask = [0; VECTOR];
    mask.copy_from_slice(&MASKS[width.min(VECTOR)..][..VECTOR]);
    let mask: u8x16 = cast(mask);
    // All the vectors before the last one, which can start before the others end.
    let others = (width - 1) / VECTOR;
    let mut left = height;
    while left > 0 {
        let count = left.min(4);
        let mut bits = u8x16::ZERO;
        for _ in 0..count {
            for index in 0..others {
                // SAFETY: This vector is before the end.
                bits |= unsafe { different_bits(part.data.map(|data| data.wrapping_add(index * VECTOR))) };
            }
            // SAFETY: Same contract.
            let last = unsafe { different_bits(part.data.map(|data| data.wrapping_add(width).wrapping_sub(VECTOR))) };
            bits |= last & mask;
            part.data = next_row(part);
        }
        if bits != u8x16::ZERO {
            return true;
        }
        left -= count;
    }
    false
}

#[inline(always)]
fn next_row(part: Part) -> [*const u8; 2] {
    let ([first, second], [first_step, second_step]) = (part.data, part.steps);
    [first.wrapping_offset(first_step), second.wrapping_offset(second_step)]
}

/// Returns bits that are all 0 if [`VECTOR`] bytes are the same in both places.
///
/// # Safety
///
/// These bytes must be readable.
#[inline(always)]
unsafe fn different_bits(places: [*const u8; 2]) -> u8x16 {
    // SAFETY: Same contract. An array of bytes has no alignment.
    let vectors = places.map(|place| unsafe { place.cast::<[u8; VECTOR]>().read() });
    let [first, second]: [u8x16; 2] = vectors.map(cast);
    first ^ second
}

/// Finds the first row that has a difference, and a row in the last tiles that have one. The images are a single tile wide.
///
/// # Safety
///
/// The images must be readable, with `height` rows of 4 to [`WIDTH`] bytes.
#[inline]
pub(crate) unsafe fn changed_rows<const TILE: usize>(images: [Rows<u8>; 2], height: usize) -> Option<(usize, usize)> {
    let width = images[0].row_len();
    let last = width.wrapping_sub(VECTOR);
    // Each kind of row has its own loop. Parts of rows can have bytes in common.
    if width > 2 * VECTOR {
        let starts = [0, VECTOR, last.min(2 * VECTOR), last];
        // SAFETY: Same contract.
        find_rows::<TILE>(images, height, |places| unsafe { vectors_differ(places, starts) })
    } else if width >= VECTOR {
        // SAFETY: Same contract.
        find_rows::<TILE>(images, height, |places| unsafe { vectors_differ(places, [0, last]) })
    } else if width >= 8 {
        let last = width - 8;
        find_rows::<TILE>(images, height, |places| {
            // SAFETY: Same contract. The rows have at least 8 bytes.
            let start = unsafe { different_word(places) };
            // SAFETY: Same as above.
            let end = unsafe { different_word(places.map(|place| place.wrapping_add(last))) };
            start | end != 0
        })
    } else {
        find_rows::<TILE>(images, height, |places| {
            // SAFETY: Same contract. The rows have a single pixel.
            let [first, second] = places.map(|place| unsafe { place.cast::<[u8; 4]>().read() });
            first != second
        })
    }
}

/// Tells whether two rows differ, in the vectors that start at some offsets.
///
/// # Safety
///
/// These vectors must be readable.
#[inline]
unsafe fn vectors_differ<const N: usize>(places: [*const u8; 2], starts: [usize; N]) -> bool {
    let mut bits = u8x16::ZERO;
    for start in starts {
        // SAFETY: Same contract.
        bits |= unsafe { different_bits(places.map(|place| place.wrapping_add(start))) };
    }
    bits != u8x16::ZERO
}

/// Returns bits that are all 0 if 8 bytes are the same in both places.
///
/// # Safety
///
/// These bytes must be readable.
#[inline]
unsafe fn different_word(places: [*const u8; 2]) -> u64 {
    // SAFETY: Same contract. An array of bytes has no alignment.
    let [first, second] = places.map(|place| u64::from_ne_bytes(unsafe { place.cast::<[u8; 8]>().read() }));
    first ^ second
}

/// Does the same as [`changed_rows`]. `differs` gets the addresses of a row in both images.
#[inline]
fn find_rows<const TILE: usize>(
    images: [Rows<u8>; 2],
    height: usize,
    differs: impl Fn([*const u8; 2]) -> bool,
) -> Option<(usize, usize)> {
    let is_changed = |y: &usize| differs(images.map(|image| image.address(*y).cast_const()));
    let first = (0..height).find(is_changed)?;
    // The other rows of this tile cannot change the result.
    let below = first / TILE * TILE + TILE;
    let last = (below..height).rev().find(is_changed);
    Some((first, last.unwrap_or(first)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two images whose rows alternate with other bytes, which all differ.
    struct Images {
        memory: [Vec<u8>; 2],
        starts: [usize; 2],
        steps: [usize; 2],
        width: usize,
        height: usize,
    }

    impl Images {
        fn new(width: usize, height: usize) -> Self {
            let (starts, steps) = ([3, 40], [width + 1, width + 70]);
            let mut images = Self {
                memory: [0, 1].map(|index| vec![if index == 0 { 0 } else { u8::MAX }; steps[index] * height + 100]),
                starts,
                steps,
                width,
                height,
            };
            for (x, y) in (0..height).flat_map(|y| (0..width).map(move |x| (x, y))) {
                let value = u8::try_from((x * 7 + y * 31) % 251).expect("below 256");
                for index in 0..2 {
                    let position = images.position(index, x, y);
                    images.memory[index][position] = value;
                }
            }
            images
        }

        fn position(&self, index: usize, x: usize, y: usize) -> usize {
            self.starts[index] + y * self.steps[index] + x
        }

        /// Changes a byte, or changes it back.
        fn flip(&mut self, x: usize, y: usize) {
            let position = self.position(1, x, y);
            self.memory[1][position] ^= 0x10;
        }

        fn rows(&self) -> [Rows<u8>; 2] {
            [0, 1].map(|index| {
                let step = i32::try_from(self.steps[index]).expect("small");
                let first = self.memory[index][self.starts[index]..].as_ptr();
                Rows::new_const(first, step, self.width, self.height).expect("valid")
            })
        }
    }

    #[test]
    fn tiles_match_for_any_width() {
        let instructions = Instructions::detect();
        for width in 64..=260 {
            for height in [1, 3, 4, 7, 16] {
                let mut images = Images::new(width, height);
                let columns = 0..width.div_ceil(WIDTH);
                let find = |images: &Images| {
                    let tiles = Tiles {
                        columns: columns.clone(),
                        rows: 0..height,
                    };
                    // SAFETY: The tiles are inside of the images.
                    let found = unsafe { changed_tiles::<0>(images.rows(), tiles.clone(), instructions) };
                    // SAFETY: Same as above.
                    let common = unsafe { changed_tiles_common::<256>(images.rows(), tiles) };
                    assert_eq!(found, common, "width {width}, height {height}");
                    found
                };
                assert_eq!(find(&images), None, "width {width}, height {height}");
                for x in (0..width).step_by(13).chain([63, width - 1]) {
                    let y = x % height;
                    images.flip(x, y);
                    assert_eq!(
                        find(&images),
                        Some((x / WIDTH, x / WIDTH)),
                        "{x} of {width}, height {height}"
                    );
                    let (other_x, other_y) = (width - 1 - x / 3, height - 1);
                    if (other_x, other_y) != (x, y) {
                        images.flip(other_x, other_y);
                        let expected = (x.min(other_x) / WIDTH, x.max(other_x) / WIDTH);
                        assert_eq!(
                            find(&images),
                            Some(expected),
                            "{x} and {other_x} of {width}, height {height}"
                        );
                        images.flip(other_x, other_y);
                    }
                    images.flip(x, y);
                }
            }
        }
    }

    #[test]
    fn rows_match_for_any_width() {
        for width in (4..=WIDTH).step_by(4) {
            for height in [1, 2, 16, 17, 40] {
                let mut images = Images::new(width, height);
                // SAFETY: The images have these rows.
                let find = |images: &Images| unsafe { changed_rows::<HEIGHT>(images.rows(), height) };
                assert_eq!(find(&images), None);
                for y in 0..height {
                    for x in 0..width {
                        images.flip(x, y);
                        assert_eq!(find(&images), Some((y, y)), "{x} of {width}, {y} of {height}");
                        images.flip(x, y);
                    }
                    images.flip(width - 1, y);
                    images.flip(0, height - 1);
                    if (width - 1, y) != (0, height - 1) {
                        let (first, last) = find(&images).expect("two changes");
                        assert_eq!((first, last / HEIGHT), (y, (height - 1) / HEIGHT));
                    }
                    images.flip(0, height - 1);
                    images.flip(width - 1, y);
                }
            }
        }
    }
}
