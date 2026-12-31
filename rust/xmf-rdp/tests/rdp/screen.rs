//! The image in which the client draws.

use xmf_rdp::{Rect, Surface};

use crate::server::{Picture, BYTES_PER_PIXEL};

pub(crate) struct Screen {
    width: usize,
    height: usize,
    stride: usize,
    pub(crate) pixels: Vec<u8>,
}

impl Screen {
    /// A screen with a color that no picture has, and bytes between the rows.
    pub(crate) fn new(width: usize, height: usize) -> Self {
        let stride = width * BYTES_PER_PIXEL + 12;
        Self {
            width,
            height,
            stride,
            pixels: vec![77; stride * height],
        }
    }

    pub(crate) fn surface(&mut self) -> Surface<'_> {
        Surface {
            data: &mut self.pixels,
            stride: self.stride,
            width: self.width,
            height: self.height,
        }
    }

    pub(crate) fn pixel(&self, x: usize, y: usize) -> &[u8] {
        &self.pixels[y * self.stride + x * BYTES_PER_PIXEL..][..BYTES_PER_PIXEL]
    }

    /// Whether a part of the screen shows the picture with the color of each pixel, except for the compression.
    pub(crate) fn has_full_chroma(&self, picture: &Picture, rect: Rect) -> bool {
        let rows = rect.y..rect.y + rect.height;
        let pixels = rows.flat_map(|y| (rect.x..rect.x + rect.width).map(move |x| (x, y)));
        let mut is_same = true;
        for (x, y) in pixels {
            // The client keeps the average of U and V if it is less than 30 away. This changes blue by up to 55.
            let limit = if x % 2 == 0 && y % 2 == 0 { 65 } else { 25 };
            let channels = self.pixel(x, y).iter().zip(picture.pixel(x, y));
            is_same &= channels.into_iter().all(|(a, b)| a.abs_diff(*b) < limit);
        }
        is_same
    }

    /// Sum of the differences with the picture.
    pub(crate) fn distance(&self, picture: &Picture) -> u64 {
        let pixels = (0..self.height).flat_map(|y| (0..self.width).map(move |x| (x, y)));
        let channels = pixels.flat_map(|(x, y)| self.pixel(x, y).iter().zip(picture.pixel(x, y)));
        channels.map(|(a, b)| u64::from(a.abs_diff(*b))).sum()
    }

    /// Whether nothing was drawn outside of the rectangles.
    pub(crate) fn is_only_drawn_in(&self, rects: &[Rect]) -> bool {
        self.pixels.iter().enumerate().all(|(i, &byte)| {
            let (x, y) = (i % self.stride / BYTES_PER_PIXEL, i / self.stride);
            let is_inside = |rect: &Rect| {
                x < self.width
                    && (rect.x..rect.x + rect.width).contains(&x)
                    && (rect.y..rect.y + rect.height).contains(&y)
            };
            byte == 77 || rects.iter().any(is_inside)
        })
    }
}
