//! The functions that need several rows at once, for images whose rows are separate slices.
//!
//! The others work on such images too: give them each row as an image with a height of 1.

pub use crate::compare::{compare32_rows, compare8_rows};
pub use crate::ycocg420::{bgra_to_chroma, bgra_to_luma, ycocg420_to_bgra_row};
