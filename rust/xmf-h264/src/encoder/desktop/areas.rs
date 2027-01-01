//! Lists of areas, in pixels and in macroblocks.

use std::ops::Range;

use super::capture::next_run;
use super::config::Area;

/// The columns and the rows of macroblocks that an area touches, in a picture of this number of macroblocks.
pub(super) fn macroblocks(area: &Area, size: [usize; 2]) -> [Range<usize>; 2] {
    let range = |start: u32, len: u32, size: usize| {
        if len == 0 {
            return 0..0;
        }
        let end = ((start as usize).saturating_add(len as usize).saturating_add(15) / 16).min(size);
        (start as usize / 16).min(end)..end
    };
    [
        range(area.left, area.width, size[0]),
        range(area.top, area.height, size[1]),
    ]
}

/// Sets the values of the macroblocks that an area touches.
pub(super) fn mark<T: Clone>(values: &mut [T], size: [usize; 2], area: &Area, value: T) {
    let [columns, rows] = macroblocks(area, size);
    for y in rows {
        values[y * size[0]..][columns.clone()].fill(value.clone());
    }
}

/// The areas of the macroblocks that `is_part` accepts, without what is outside the picture.
pub(super) fn areas(
    [mb_width, mb_height]: [usize; 2],
    [width, height]: [usize; 2],
    is_part: impl Fn(usize) -> bool,
    out: &mut Vec<Area>,
) {
    out.clear();
    // The areas that end at the row above start here.
    let mut first = 0;
    for y in 0..mb_height {
        let end = out.len();
        let mut next_first = end;
        let mut x = 0;
        while let Some(run) = next_run(x..mb_width, |x| is_part(y * mb_width + x)) {
            x = run.end;
            let (left, right) = (16 * run.start, (16 * run.end).min(width));
            let (top, bottom) = (16 * y, (16 * y + 16).min(height));
            if right <= left || bottom <= top {
                continue;
            }
            let area = Area {
                left: left as u32,
                top: top as u32,
                width: (right - left) as u32,
                height: (bottom - top) as u32,
            };
            let above = out[first..end].iter().position(|above| {
                above.left == area.left && above.width == area.width && above.top + above.height == area.top
            });
            if let Some(above) = above {
                // It moves to the end, with those that the next row can extend.
                out[first + above].height += area.height;
                next_first = next_first.min(first + above);
            } else {
                out.push(area);
            }
        }
        first = next_first;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_the_macroblocks() {
        let flags = [
            [0, 1, 1, 0], //
            [1, 1, 1, 0],
            [1, 1, 1, 1],
            [0, 0, 0, 1],
        ];
        let mut out = Vec::new();
        areas([4, 4], [60, 58], |index| flags[index / 4][index % 4] == 1, &mut out);
        let area = |left, top, width, height| Area {
            left,
            top,
            width,
            height,
        };
        assert_eq!(
            out,
            [
                area(16, 0, 32, 16),
                area(0, 16, 48, 16),
                area(0, 32, 60, 16),
                area(48, 48, 12, 10)
            ]
        );
        areas([4, 4], [64, 64], |index| index % 4 != 2, &mut out);
        assert_eq!(out, [area(0, 0, 32, 64), area(48, 0, 16, 64)]);
    }

    #[test]
    fn areas_can_be_outside() {
        use super::mark as areas_mark;
        let mut flags = vec![false; 12];
        let mut mark = |left, top, width, height| {
            flags.fill(false);
            areas_mark(
                &mut flags,
                [4, 3],
                &Area {
                    left,
                    top,
                    width,
                    height,
                },
                true,
            );
            flags.iter().filter(|&&flag| flag).count()
        };
        assert_eq!(mark(15, 0, 2, 1), 2);
        assert_eq!(mark(16, 16, 16, 16), 1);
        assert_eq!(mark(0, 0, 0, 40), 0);
        assert_eq!(mark(1000, 0, 5, 5), 0);
        assert_eq!(mark(u32::MAX, u32::MAX, u32::MAX, u32::MAX), 0);
        assert_eq!(mark(0, 0, u32::MAX, u32::MAX), 12);
    }
}
