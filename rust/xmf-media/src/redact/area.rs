use core::ops::Range;

use xmf_color::{ChromaFormat, Plane, PlaneMut, Range as ColorRange};

use super::style::{Part, BLUR_RADIUS, SQUARE};
use crate::{Colors, PictureFormat, RedactStyle};

/// How long before a time the pictures are already hidden.
///
/// The recorder can write the last picture of a group again as a key frame, one millisecond later. Whoever chooses the time of the key
/// frame wants to hide both.
const MARGIN_NS: u64 = 100_000_000;

/// Largest error of the times of a copy, whose unit can be another one.
pub(super) const MAX_TIME_ERROR_NS: u64 = 1_000_000;

/// Part of the pictures to hide during a time. See [`Redactor::add_area`](crate::Redactor::add_area).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RedactArea {
    /// First column, from the left.
    pub x: u32,
    /// First row, from the top.
    pub y: u32,
    /// Number of columns.
    pub width: u32,
    /// Number of rows.
    pub height: u32,
    /// Start, in nanoseconds.
    pub start_ns: u64,
    /// End, in nanoseconds. It can be [`u64::MAX`].
    pub end_ns: u64,
    /// Width and height of the pictures that the area is for, when it is not the [size](crate::Redactor::size) that the file tells.
    /// Pictures of another size become entirely black during this time.
    pub picture_size: Option<(u32, u32)>,
    /// What replaces the content. Only black is safe.
    pub style: RedactStyle,
}

/// Area that is right for a file.
#[derive(Debug, Clone)]
pub(super) struct HiddenArea {
    region: Region,
    style: RedactStyle,
    /// Width and height of its pictures.
    size: (u32, u32),
    /// The time, with its margin.
    pub(super) time: Range<u64>,
}

impl HiddenArea {
    /// Returns `None` if the area is empty, or not entirely in the picture.
    pub(super) fn new(area: &RedactArea, file_size: (u32, u32)) -> Option<Self> {
        let size = area.picture_size.unwrap_or(file_size);
        let right = area.x.checked_add(area.width).filter(|right| *right <= size.0)?;
        let bottom = area.y.checked_add(area.height).filter(|bottom| *bottom <= size.1)?;
        if area.width == 0 || area.height == 0 {
            return None;
        }
        let even = |end: u32, size: u32| end.checked_next_multiple_of(2).map_or(size, |end| end.min(size));
        Some(Self {
            region: Region {
                left: area.x & !1,
                top: area.y & !1,
                right: even(right, size.0),
                bottom: even(bottom, size.1),
            },
            style: area.style,
            size,
            time: with_margin(area.start_ns..area.end_ns)?,
        })
    }

    /// Returns the area to check in the copy, where the times can be a little different.
    pub(super) fn to_check(&self) -> Self {
        let start = self.time.start.saturating_add(MAX_TIME_ERROR_NS);
        let end = self.time.end.saturating_sub(MAX_TIME_ERROR_NS);
        Self {
            // The start is not the one of the application, which comes later.
            time: start..end.max(start.saturating_add(1)),
            ..self.clone()
        }
    }
}

/// Adds the margin before a time. Returns `None` if there is nothing between its start and its end.
pub(super) fn with_margin(time: Range<u64>) -> Option<Range<u64>> {
    (!time.is_empty()).then(|| time.start.saturating_sub(MARGIN_NS)..time.end)
}

/// Tells whether two times have a moment in common. An empty one counts as a moment.
pub(super) fn is_during(shown: &Range<u64>, time: &Range<u64>) -> bool {
    let shown_end = shown.end.max(shown.start.saturating_add(1));
    shown.start < time.end && shown_end > time.start
}

/// Returns what to hide in a picture of this size, and how.
pub(super) fn regions<'a>(
    areas: &'a [HiddenArea],
    shown: &'a Range<u64>,
    size: (u32, u32),
) -> impl Iterator<Item = (Region, RedactStyle)> + 'a {
    let areas = areas.iter().filter(|area| is_during(shown, &area.time));
    areas.map(move |area| {
        if area.size == size {
            (area.region, area.style)
        } else {
            // It is not known where the content is.
            let whole = Region {
                left: 0,
                top: 0,
                right: size.0,
                bottom: size.1,
            };
            (whole, RedactStyle::Black)
        }
    })
}

/// Part of a picture. Its sides are even, except at the end of a picture whose size is odd.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Region {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

/// Part of a plane, as a range of bytes in some of its rows.
struct PlanePart {
    rows: Range<usize>,
    bytes: Range<usize>,
}

impl Region {
    /// How far the traces of what is around go.
    const EDGE: u32 = 16;

    /// Largest average of a region that is too small to have an inside. Encoders make up to 13.
    const MAX_AVERAGE_DIFFERENCE: u64 = 32;

    /// Hides the region.
    pub(super) fn hide(&self, style: RedactStyle, format: &PictureFormat, planes: [PlaneMut<'_>; 3]) {
        // No encoder takes more than 8 bits.
        if style == RedactStyle::Black || format.bit_depth > 8 {
            return self.fill(format, planes);
        }
        for (index, plane) in planes.into_iter().enumerate() {
            let PlanePart { rows, bytes: columns } = self.in_plane(index, format);
            let mut part = Part {
                data: plane.data,
                stride: plane.stride,
                rows,
                columns,
            };
            let (half_width, half_height) = halves(index, format.chroma);
            let scaled = |len: usize, is_half: bool| if is_half { len / 2 } else { len };
            let of = |len: usize| (scaled(len, half_width), scaled(len, half_height));
            if style == RedactStyle::SquaresNotSafe {
                let (width, height) = of(SQUARE);
                part.make_squares(width, height);
            } else {
                let (radius_x, radius_y) = of(BLUR_RADIUS);
                part.blur(radius_x, radius_y);
            }
        }
    }

    /// Makes the region black.
    pub(super) fn fill(&self, format: &PictureFormat, planes: [PlaneMut<'_>; 3]) {
        let black = black(format.known_colors(), format.bit_depth);
        for (index, (plane, black)) in planes.into_iter().zip(black).enumerate() {
            let part = self.in_plane(index, format);
            let rows = plane.data.chunks_mut(plane.stride.max(1));
            for row in rows.take(part.rows.end).skip(part.rows.start) {
                let row = &mut row[part.bytes.clone()];
                if format.bit_depth > 8 {
                    row.chunks_exact_mut(2)
                        .for_each(|sample| sample.copy_from_slice(&black.to_ne_bytes()));
                } else {
                    row.fill(black.to_ne_bytes()[usize::from(cfg!(target_endian = "big"))]);
                }
            }
        }
    }

    /// Tells whether the region is black in a picture of 8 bits, as well as an encoder can do it.
    ///
    /// What is around the region leaves traces in it, up to [`EDGE`](Self::EDGE) pixels inside. A region without more than its edges
    /// only has to be black on average.
    pub(super) fn is_black(&self, format: &PictureFormat, planes: [Plane<'_>; 3]) -> bool {
        /// Largest difference with black inside of the region. Encoders usually make 2, and up to 16 next to strong colors.
        const MAX_DIFFERENCE: u16 = 16;

        /// Largest difference of the few samples that can have more. VP8 and AV1 make up to 20 for one or two of them.
        const MAX_RARE_DIFFERENCE: u16 = 24;

        /// Most samples of a plane that can have more, and one in how many. They are too few and too dark to show anything.
        const MAX_RARE: usize = 4;
        const RARE: usize = 100;

        let inside = Self {
            left: self.left.saturating_add(Self::EDGE),
            top: self.top.saturating_add(Self::EDGE),
            right: self.right.saturating_sub(Self::EDGE),
            bottom: self.bottom.saturating_sub(Self::EDGE),
        };
        let has_inside = inside.left < inside.right && inside.top < inside.bottom;
        let black = black(format.known_colors(), format.bit_depth);
        planes
            .into_iter()
            .zip(black)
            .enumerate()
            .all(|(index, (plane, black))| {
                let part = if has_inside { inside } else { *self }.in_plane(index, format);
                let rows = plane.data.chunks(plane.stride.max(1));
                let rows = rows.take(part.rows.end).skip(part.rows.start);
                let mut differences = rows
                    .flat_map(|row| &row[part.bytes.clone()])
                    .map(|sample| u16::from(*sample).abs_diff(black));
                let count = part.rows.len() * part.bytes.len();
                if has_inside {
                    let mut remaining = (count / RARE).min(MAX_RARE);
                    return differences.all(|difference| {
                        if difference <= MAX_DIFFERENCE {
                            return true;
                        }
                        let is_accepted = difference <= MAX_RARE_DIFFERENCE && remaining > 0;
                        remaining = remaining.saturating_sub(1);
                        is_accepted
                    });
                }
                differences.map(u64::from).sum::<u64>() <= count as u64 * Self::MAX_AVERAGE_DIFFERENCE
            })
    }

    fn in_plane(&self, index: usize, format: &PictureFormat) -> PlanePart {
        if index > 0 && format.chroma == ChromaFormat::Monochrome {
            return PlanePart {
                rows: 0..0,
                bytes: 0..0,
            };
        }
        let (half_width, half_height) = halves(index, format.chroma);
        // The picture is in memory, so these positions fit.
        let samples = |start: u32, end: u32, is_half: bool| {
            if is_half {
                (start / 2) as usize..end.div_ceil(2) as usize
            } else {
                start as usize..end as usize
            }
        };
        let columns = samples(self.left, self.right, half_width);
        let sample_len = if format.bit_depth > 8 { 2 } else { 1 };
        PlanePart {
            rows: samples(self.top, self.bottom, half_height),
            bytes: columns.start * sample_len..columns.end * sample_len,
        }
    }
}

/// Tells whether a plane has half the width and half the height of the picture.
fn halves(index: usize, chroma: ChromaFormat) -> (bool, bool) {
    match (index, chroma) {
        (0, _) | (_, ChromaFormat::I444 | ChromaFormat::Monochrome) => (false, false),
        (_, ChromaFormat::I420) => (true, true),
        (_, ChromaFormat::I422) => (true, false),
        (_, ChromaFormat::I440) => (false, true),
    }
}

/// Returns Y, U and V of black.
fn black(colors: Colors, bit_depth: u8) -> [u16; 3] {
    let shift = bit_depth.saturating_sub(8);
    // In the studio range, players show 0 like 16. So this is right when the range is not known.
    let lowest = if colors.range == Some(ColorRange::Studio) {
        16
    } else {
        0
    };
    // The planes are green, blue and red.
    let is_rgb = colors.matrix == 0;
    let chroma = if is_rgb { lowest } else { 128 };
    [lowest, chroma, chroma].map(|level| level << shift)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::cast_possible_truncation)] // The pictures are small.
mod tests {
    use super::*;

    const CHROMAS: [ChromaFormat; 5] = [
        ChromaFormat::Monochrome,
        ChromaFormat::I420,
        ChromaFormat::I422,
        ChromaFormat::I440,
        ChromaFormat::I444,
    ];
    /// An odd size, as VP8, VP9 and AV1 can have.
    const SIZE: (u32, u32) = (61, 47);

    fn format(chroma: ChromaFormat, bit_depth: u8, colors: Colors) -> PictureFormat {
        PictureFormat {
            width: SIZE.0,
            height: SIZE.1,
            bit_depth,
            chroma,
            colors,
            file_colors: Colors::UNKNOWN,
        }
    }

    fn region(x: u32, y: u32, width: u32, height: u32) -> Region {
        let area = RedactArea {
            x,
            y,
            width,
            height,
            end_ns: 1,
            ..RedactArea::default()
        };
        HiddenArea::new(&area, SIZE).unwrap().region
    }

    /// Planes of three bytes for each sample, which is more than any format needs.
    fn planes(seed: usize) -> [Vec<u8>; 3] {
        let len = 61 * 47 * 3;
        [0, 1, 2].map(|plane| {
            (0..len)
                .map(|index| (index * 7 + index / 61 + plane + seed) as u8)
                .collect()
        })
    }

    fn fill(region: Region, format: &PictureFormat, planes: &mut [Vec<u8>; 3]) {
        let stride = 61 * 3;
        region.fill(format, planes.each_mut().map(|data| PlaneMut { data, stride }));
    }

    #[test]
    fn nothing_of_the_area_stays() {
        for chroma in CHROMAS {
            for bit_depth in [8, 10] {
                let format = format(chroma, bit_depth, Colors::SCREEN);
                for region in [
                    region(0, 0, 61, 47),
                    region(1, 1, 1, 1),
                    region(33, 7, 27, 39),
                    region(60, 46, 1, 1),
                ] {
                    // Two pictures that are only the same outside of the area.
                    let original = planes(0);
                    let mut first = original.clone();
                    let mut second = original.clone();
                    let sample_len = usize::from(bit_depth > 8) + 1;
                    let mut inside = 0;
                    for (index, plane) in second.iter_mut().enumerate() {
                        let is_half = |halves: &[ChromaFormat]| index > 0 && halves.contains(&chroma);
                        let shift_x = u32::from(is_half(&[ChromaFormat::I420, ChromaFormat::I422]));
                        let shift_y = u32::from(is_half(&[ChromaFormat::I420, ChromaFormat::I440]));
                        for (position, byte) in plane.iter_mut().enumerate() {
                            let (x, y) = (position % 183 / sample_len, position / 183);
                            // Any pixel that has this sample.
                            let is_in = |x: u32, y: u32| {
                                (region.left..region.right).contains(&x) && (region.top..region.bottom).contains(&y)
                            };
                            if (index == 0 || chroma != ChromaFormat::Monochrome)
                                && is_in((x as u32) << shift_x, (y as u32) << shift_y)
                            {
                                *byte = !*byte;
                                inside += 1;
                            }
                        }
                    }
                    assert!(inside > 0 && first != second);
                    fill(region, &format, &mut first);
                    fill(region, &format, &mut second);
                    assert!(first == second, "{chroma:?}, {bit_depth} bits, {region:?}");
                    let changed = first.iter().flatten().zip(original.iter().flatten());
                    assert!(changed.filter(|(new, old)| new != old).count() <= inside);
                }
            }
        }
    }

    #[test]
    fn black_depends_on_the_colors() {
        let studio = Some(ColorRange::Studio);
        assert_eq!(black(Colors::SCREEN, 8), [0, 128, 128]);
        assert_eq!(black(Colors::UNKNOWN, 8), [0, 128, 128]);
        assert_eq!(
            black(
                Colors {
                    matrix: 1,
                    range: studio
                },
                10
            ),
            [64, 512, 512]
        );
        assert_eq!(
            black(
                Colors {
                    matrix: 0,
                    range: studio
                },
                8
            ),
            [16, 16, 16]
        );
    }

    #[test]
    fn what_is_not_black_is_found() {
        let format = format(ChromaFormat::I420, 8, Colors::SCREEN);
        let stride = 61 * 3;
        let is_black = |region: Region, planes: &[Vec<u8>; 3]| {
            region.is_black(&format, planes.each_ref().map(|data| Plane { data, stride }))
        };
        let whole = region(0, 0, 61, 47);
        let mut picture = planes(0);
        assert!(!is_black(whole, &picture));
        fill(whole, &format, &mut picture);
        assert!(is_black(whole, &picture));
        for (plane, x, y) in [(0, 30, 20), (1, 15, 10), (2, 15, 10)] {
            let mut picture = picture.clone();
            // What an encoder does, and then more.
            picture[plane][y * stride + x] ^= 8;
            assert!(is_black(whole, &picture));
            picture[plane][y * stride + x] ^= 32;
            assert!(!is_black(whole, &picture), "plane {plane}");
        }

        // A few samples can be a little further, but not all of a tiny place.
        let with = |plane: usize, difference: u8, count: usize| {
            let mut picture = picture.clone();
            for index in 0..count {
                picture[plane][(18 + index / 3) * stride + 20 + index % 3] ^= difference;
            }
            picture
        };
        for (difference, count, expected) in [
            (16, 9, true),
            (17, 4, true),
            (24, 4, true),
            (17, 5, false),
            (25, 1, false),
        ] {
            let picture = with(0, difference, count);
            assert_eq!(is_black(whole, &picture), expected, "{count} samples with {difference}");
        }
        let narrow = region(4, 2, 34, 34);
        assert!(is_black(narrow, &with(0, 16, 9)));
        assert!(!is_black(narrow, &with(0, 17, 1)));

        let small = region(20, 20, 4, 4);
        assert!(is_black(small, &picture));
        picture[0].fill(255);
        assert!(!is_black(small, &picture));
    }

    #[test]
    fn times_have_a_margin() {
        let time = with_margin(MARGIN_NS + 5..MARGIN_NS + 6).unwrap();
        assert_eq!(time, 5..MARGIN_NS + 6);
        assert_eq!(with_margin(5..u64::MAX), Some(0..u64::MAX));
        assert_eq!(with_margin(5..5), None);
        assert!(is_during(&(0..6), &time) && !is_during(&(0..5), &time));
        assert!(is_during(&(5..5), &time) && !is_during(&(4..4), &time));
    }
}
