//! Vectors as large as the pictures, whose creation can fail.

use crate::error::{DecodeError, Result};

/// Makes a vector longer. The memory that it may need is not touched before.
pub(crate) fn grow<T: Copy + Default>(values: &mut Vec<T>, len: usize) -> Result<()> {
    if len > values.len() {
        values
            .try_reserve_exact(len - values.len())
            .map_err(|_| DecodeError::OutOfMemory)?;
        values.resize(len, T::default());
    }
    Ok(())
}

/// Returns an empty vector with room for `len` values.
pub(crate) fn with_room<T>(len: usize) -> Result<Vec<T>> {
    let mut values = Vec::new();
    values.try_reserve_exact(len).map_err(|_| DecodeError::OutOfMemory)?;
    Ok(values)
}

/// Returns `len` zeros.
pub(crate) fn zeros<T: Copy + Default>(len: usize) -> Result<Vec<T>> {
    let mut values = Vec::new();
    grow(&mut values, len)?;
    Ok(values)
}
