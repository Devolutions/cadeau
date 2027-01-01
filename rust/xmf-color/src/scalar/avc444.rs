//! The two views of AVC444, one sample at a time, as the formulas of MS-RDPEGFX have them.

use super::{bgra_pixel, chroma, luma_row};
use crate::avc444::{Avc444, Avc444Layout, Avc444Mut, ChromaFilter};
use crate::error::{ConvertError, PlaneName};
use crate::plane::{check_plane, Plane, PlaneMut, Size, Yuv420, BYTES_PER_PIXEL};

/// Does the same as [`avc444_to_bgra`](crate::avc444_to_bgra) for a whole frame, one pixel at a time.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold its picture, or when the size of the views is not possible.
pub fn avc444_to_bgra(
    src: &Avc444<Yuv420<'_>>,
    filter: ChromaFilter,
    dst: &mut PlaneMut<'_>,
    size: Size,
) -> Result<(), ConvertError> {
    src.check(size)?;
    check_bgra((dst.data.len(), dst.stride), size)?;
    for y in 0..size.height {
        for x in 0..size.width {
            let [u, v] = [Component::U, Component::V].map(|component| joined(src, filter, component, x, y));
            let pixel = bgra_pixel(sample(src.main.y, x, y), u, v);
            dst.data[y * dst.stride + x * BYTES_PER_PIXEL..][..BYTES_PER_PIXEL].copy_from_slice(&pixel);
        }
    }
    Ok(())
}

/// Does the same as [`bgra_to_avc444`](crate::bgra_to_avc444) for a whole frame, one sample at a time.
///
/// # Errors
///
/// Fails without writing anything when a plane cannot hold its picture, or when the size of the views is not possible.
pub fn bgra_to_avc444(src: Plane<'_>, size: Size, dst: &mut Avc444Mut<'_>) -> Result<(), ConvertError> {
    dst.check(size)?;
    check_bgra((src.data.len(), src.stride), size)?;
    if size.is_empty() {
        return Ok(());
    }
    let pixel = |x: usize, y: usize| {
        let start = y.min(size.height - 1) * src.stride + x.min(size.width - 1) * BYTES_PER_PIXEL;
        &src.data[start..][..BYTES_PER_PIXEL]
    };
    let chroma_at = |component: Component, x: usize, y: usize| {
        let pixel = pixel(x, y);
        chroma([pixel[0], pixel[1], pixel[2]].map(i32::from))[component as usize]
    };
    let Size { width, height } = dst.size;
    for y in 0..height {
        for x in 0..width {
            if let Some(main) = &mut dst.main {
                luma_row(pixel(x, y), &mut main.y.data[y * main.y.stride + x..][..1]);
            }
            for component in [Component::U, Component::V] {
                if let (Some(view), Some(place)) = (&mut dst.auxiliary, place(dst.layout, width, component, x, y)) {
                    let plane = [&mut view.y, &mut view.u, &mut view.v].into_iter().nth(place.plane);
                    let plane = plane.expect("there are three planes");
                    plane.data[place.y * plane.stride + place.x] = chroma_at(component, x, y);
                }
                if let (Some(view), 0, 0) = (&mut dst.main, x % 2, y % 2) {
                    let block = [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)];
                    let sum: u16 = block.map(|(x, y)| u16::from(chroma_at(component, x, y))).iter().sum();
                    let plane = match component {
                        Component::U => &mut view.u,
                        Component::V => &mut view.v,
                    };
                    plane.data[y / 2 * plane.stride + x / 2] = ((sum + 2) / 4).to_le_bytes()[0];
                }
            }
        }
    }
    Ok(())
}

fn check_bgra(buffer: (usize, usize), size: Size) -> Result<(), ConvertError> {
    if size.is_empty() {
        return Ok(());
    }
    let overflow = ConvertError::SizeOverflow { size };
    let row_len = size.width.checked_mul(BYTES_PER_PIXEL).ok_or(overflow)?;
    check_plane(PlaneName::Bgra, buffer, row_len, size.height, size)
}

#[derive(Clone, Copy)]
enum Component {
    U,
    V,
}

/// Where a sample of U or V is in the auxiliary view.
struct Place {
    /// 0 for Y, 1 for U and 2 for V.
    plane: usize,
    x: usize,
    y: usize,
}

/// Finds a sample of the 4:4:4 picture. There is none for the even columns of the even rows.
fn place(layout: Avc444Layout, width: usize, component: Component, x: usize, y: usize) -> Option<Place> {
    let is_v = component as usize;
    match (layout, x % 2, y % 2) {
        (_, 0, 0) => None,
        // B4 and B5
        (Avc444Layout::V1, _, 1) => Some(Place {
            plane: 0,
            x,
            y: y / 16 * 16 + y % 16 / 2 + 8 * is_v,
        }),
        // B6 and B7
        (Avc444Layout::V1, _, _) => Some(Place {
            plane: 1 + is_v,
            x: x / 2,
            y: y / 2,
        }),
        // B4 and B5
        (Avc444Layout::V2, 1, _) => Some(Place {
            plane: 0,
            x: x / 2 + width / 2 * is_v,
            y,
        }),
        // B6 to B9
        (Avc444Layout::V2, _, _) => Some(Place {
            plane: if x % 4 == 0 { 1 } else { 2 },
            x: x / 4 + width / 4 * is_v,
            y: y / 2,
        }),
    }
}

fn sample(plane: Plane<'_>, x: usize, y: usize) -> u8 {
    plane.data[y * plane.stride + x]
}

/// U or V of a pixel.
fn joined(src: &Avc444<Yuv420<'_>>, filter: ChromaFilter, component: Component, x: usize, y: usize) -> u8 {
    let auxiliary = [src.auxiliary.y, src.auxiliary.u, src.auxiliary.v];
    let find = |x: usize, y: usize| {
        let place = place(src.layout, src.size.width, component, x, y)?;
        Some(sample(auxiliary[place.plane], place.x, place.y))
    };
    find(x, y).unwrap_or_else(|| {
        let plane = match component {
            Component::U => src.main.u,
            Component::V => src.main.v,
        };
        let average = sample(plane, x / 2, y / 2);
        let others = [(x + 1, y), (x, y + 1), (x + 1, y + 1)].map(|(x, y)| find(x, y).map_or(0, i32::from));
        let restored = (4 * i32::from(average) - others.iter().sum::<i32>()).clamp(0, 255);
        let is_used = match filter {
            ChromaFilter::Threshold => (restored - i32::from(average)).abs() >= 30,
            ChromaFilter::Always => true,
            ChromaFilter::Off => false,
        };
        if is_used {
            restored.to_le_bytes()[0]
        } else {
            average
        }
    })
}
