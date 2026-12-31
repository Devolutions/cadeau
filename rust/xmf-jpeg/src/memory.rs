//! Vectors as large as the pictures, whose creation can fail.

use crate::error::OutOfMemory;

/// Makes a vector longer.
///
/// It gets more room than needed when it grows little by little, so that its content is not copied each time.
pub(crate) fn grow<T: Copy>(values: &mut Vec<T>, len: usize, value: T) -> Result<(), OutOfMemory> {
    if len > values.len() {
        values.try_reserve(len - values.len()).map_err(|_| OutOfMemory)?;
        values.resize(len, value);
    }
    Ok(())
}

/// Returns `len` zeros.
pub(crate) fn zeros<T: Copy + Default>(len: usize) -> Result<Vec<T>, OutOfMemory> {
    let mut values = Vec::new();
    values.try_reserve_exact(len).map_err(|_| OutOfMemory)?;
    values.resize(len, T::default());
    Ok(values)
}

/// Returns a copy of the values.
pub(crate) fn copy<T: Copy>(values: &[T]) -> Result<Vec<T>, OutOfMemory> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(values.len()).map_err(|_| OutOfMemory)?;
    copy.extend_from_slice(values);
    Ok(copy)
}
