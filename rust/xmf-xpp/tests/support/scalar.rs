//! Plain versions of all functions, one pixel at a time, with the formulas of the generic C code.
//!
//! They define the expected results, and expect valid arguments.

use xmf_xpp::{Plane, PlaneMut, Rect, Size};

use super::Checked;

pub(crate) fn row_start(start: usize, stride: isize, y: usize) -> usize {
    let y = isize::try_from(y).expect("small test sizes");
    start.checked_add_signed(y * stride).expect("row inside the buffer")
}

fn get<T: Copy>(plane: Plane<'_, T>, x: usize, y: usize) -> T {
    plane.data[row_start(plane.start, plane.stride, y) + x]
}

fn set<T>(plane: &mut PlaneMut<'_, T>, x: usize, y: usize, value: T) {
    plane.data[row_start(plane.start, plane.stride, y) + x] = value;
}

fn positions(width: usize, height: usize) -> impl Iterator<Item = (usize, usize)> {
    (0..height).flat_map(move |y| (0..width).map(move |x| (x, y)))
}

/// Returns B, G, R and A.
fn pixel(plane: Plane<'_, u8>, x: usize, y: usize) -> [i32; 4] {
    [0, 1, 2, 3].map(|channel| i32::from(get(plane, x * 4 + channel, y)))
}

fn set_pixel(plane: &mut PlaneMut<'_, u8>, x: usize, y: usize, pixel: [i32; 4]) {
    for (channel, value) in pixel.into_iter().enumerate() {
        set(plane, x * 4 + channel, y, wrap_u8(value));
    }
}

fn wrap_u8(value: i32) -> u8 {
    value.to_le_bytes()[0]
}

fn to_i16(value: i32) -> i16 {
    i16::try_from(value).expect("the forward conversions fit in 16 bits")
}

fn clamp([b, g, r]: [i32; 3]) -> [i32; 4] {
    [b.clamp(0, 255), g.clamp(0, 255), r.clamp(0, 255), 255]
}

pub(crate) fn copy_bytes(src: Plane<'_, u8>, dst: &mut PlaneMut<'_, u8>, width: usize, height: usize) {
    for (x, y) in positions(width, height) {
        set(dst, x, y, get(src, x, y));
    }
}

pub(crate) fn copy_rect(src: Plane<'_, u8>, dst: &mut PlaneMut<'_, u8>, size: Size) -> Checked {
    copy_bytes(src, dst, size.width * 4, size.height);
    Ok(())
}

pub(crate) fn move_rect(data: &mut [u8], stride: isize, src_start: usize, dst_start: usize, size: Size) -> Checked {
    let before = data.to_vec();
    let src = Plane {
        data: &before,
        start: src_start,
        stride,
    };
    let mut dst = PlaneMut {
        data,
        start: dst_start,
        stride,
    };
    copy_rect(src, &mut dst, size)
}

/// Finds the tiles that contain a difference, with the size of a tile in bytes and rows.
fn changed_tiles(
    first: Plane<'_, u8>,
    second: Plane<'_, u8>,
    size: Size,
    bytes_per_pixel: usize,
    tile: usize,
) -> Option<Rect> {
    let changed: Vec<(usize, usize)> = positions(size.width * bytes_per_pixel, size.height)
        .filter(|(x, y)| get(first, *x, *y) != get(second, *x, *y))
        .map(|(x, y)| (x / bytes_per_pixel / tile, y / tile))
        .collect();
    let columns = || changed.iter().map(|(x, _)| *x);
    let rows = || changed.iter().map(|(_, y)| *y);
    let (left, top) = (columns().min()?, rows().min()?);
    Some(Rect {
        x: left * tile,
        y: top * tile,
        width: (columns().max()? + 1 - left) * tile,
        height: (rows().max()? + 1 - top) * tile,
    })
}

pub(crate) fn compare32(first: Plane<'_, u8>, second: Plane<'_, u8>, size: Size) -> Checked<Option<Rect>> {
    let tiles = changed_tiles(first, second, size, 4, 16);
    Ok(tiles.map(|rect| Rect {
        width: rect.width.min(size.width - rect.x),
        height: rect.height.min(size.height - rect.y),
        ..rect
    }))
}

pub(crate) fn compare8(first: Plane<'_, u8>, second: Plane<'_, u8>, size: Size) -> Checked<Option<Rect>> {
    Ok(changed_tiles(first, second, size, 1, 4))
}

pub(crate) fn multiply_alpha(src: Plane<'_, u8>, dst: &mut PlaneMut<'_, u8>, size: Size) -> Checked {
    for (x, y) in positions(size.width, size.height) {
        let [b, g, r, a] = pixel(src, x, y);
        set_pixel(dst, x, y, [b * a / 255, g * a / 255, r * a / 255, a]);
    }
    Ok(())
}

pub(crate) fn unmultiply_alpha(src: Plane<'_, u8>, dst: &mut PlaneMut<'_, u8>, size: Size) -> Checked {
    for (x, y) in positions(size.width, size.height) {
        let [b, g, r, a] = pixel(src, x, y);
        let divide = |color: i32| if a == 0 { 0 } else { color * 255 / a };
        set_pixel(dst, x, y, [divide(b), divide(g), divide(r), a]);
    }
    Ok(())
}

pub(crate) fn bgra_to_a710(src: Plane<'_, u8>, dst: &mut [PlaneMut<'_, i16>; 3], size: Size) -> Checked {
    for (x, y) in positions(size.width, size.height) {
        let [b, g, r, _] = pixel(src, x, y);
        let t = b - g;
        let v = r - g;
        let values = [g + ((v + t) >> 2) - 128, t - (v >> 1), v];
        for (plane, value) in dst.iter_mut().zip(values) {
            set(plane, x, y, to_i16(value));
        }
    }
    Ok(())
}

pub(crate) fn a710_to_bgra(src: [Plane<'_, i16>; 3], dst: &mut PlaneMut<'_, u8>, size: Size) -> Checked {
    for (x, y) in positions(size.width, size.height) {
        let [luma, u, v] = src.map(|plane| i32::from(get(plane, x, y)));
        let t = u + (v >> 1);
        let g = luma + 128 - ((v + t) >> 2);
        set_pixel(dst, x, y, clamp([t + g, g, v + g]));
    }
    Ok(())
}

/// Returns Y, Co and Cg.
fn to_ycocg([b, g, r, _]: [i32; 4]) -> [i32; 3] {
    let co = r - b;
    let t = b + (co >> 1);
    let cg = g - t;
    [t + (cg >> 1), co, cg]
}

fn from_ycocg([luma, co, cg]: [i32; 3]) -> [i32; 4] {
    let t = luma - (cg >> 1);
    let b = t - (co >> 1);
    clamp([b, cg + t, b + co])
}

pub(crate) fn bgra_to_ycocg(src: Plane<'_, u8>, dst: &mut [PlaneMut<'_, i16>; 3], size: Size) -> Checked {
    for (x, y) in positions(size.width, size.height) {
        let [luma, co, cg] = to_ycocg(pixel(src, x, y));
        for (plane, value) in dst.iter_mut().zip([luma - 128, co, cg]) {
            set(plane, x, y, to_i16(value));
        }
    }
    Ok(())
}

pub(crate) fn ycocg_to_bgra(src: [Plane<'_, i16>; 3], dst: &mut PlaneMut<'_, u8>, size: Size) -> Checked {
    for (x, y) in positions(size.width, size.height) {
        let [luma, co, cg] = src.map(|plane| i32::from(get(plane, x, y)));
        set_pixel(dst, x, y, from_ycocg([luma + 128, co, cg]));
    }
    Ok(())
}

/// Writes all of Y at odd sizes, like the Halide version.
pub(crate) fn bgra_to_ycocg420(src: Plane<'_, u8>, dst: &mut [PlaneMut<'_, u8>; 3], size: Size) -> Checked {
    for (x, y) in positions(size.width, size.height) {
        let [luma, _, _] = to_ycocg(pixel(src, x, y));
        set(&mut dst[0], x, y, wrap_u8(luma));
    }
    for (x, y) in positions(size.width / 2, size.height / 2) {
        for plane in [1, 2] {
            let block = [(0, 0), (1, 0), (0, 1), (1, 1)];
            let sum: i32 = block
                .map(|(dx, dy)| to_ycocg(pixel(src, 2 * x + dx, 2 * y + dy))[plane])
                .iter()
                .sum();
            set(&mut dst[plane], x, y, wrap_u8((sum + 1024) >> 3));
        }
    }
    Ok(())
}

/// Skips the last column or row at odd sizes, like the generic and SIMD versions.
pub(crate) fn ycocg420_to_bgra(src: [Plane<'_, u8>; 3], dst: &mut PlaneMut<'_, u8>, size: Size) -> Checked {
    for (x, y) in positions(size.width / 2 * 2, size.height / 2 * 2) {
        let luma = i32::from(get(src[0], x, y));
        let [co, cg] = [src[1], src[2]].map(|plane| i32::from(get(plane, x / 2, y / 2)) * 2 - 255);
        set_pixel(dst, x, y, from_ycocg([luma, co, cg]));
    }
    Ok(())
}
