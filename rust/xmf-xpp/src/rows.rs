//! The functions for images whose rows are separate slices.
//!
//! Most of them convert one row. They give the same result as the functions for whole images.

pub use crate::a710::{a710_to_bgra_row, bgra_to_a710_row};
pub use crate::alpha::{
    multiply_alpha_row, multiply_alpha_row_in_place, unmultiply_alpha_row, unmultiply_alpha_row_in_place,
};
pub use crate::compare::{compare32_rows, compare32_rows_with_hint, compare8_rows};
pub use crate::ycocg::{bgra_to_ycocg_row, ycocg_to_bgra_row};
pub use crate::ycocg420::{bgra_to_chroma, bgra_to_luma, ycocg420_to_bgra_row};
