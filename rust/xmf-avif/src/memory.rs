//! Vectors whose size comes from the file, so that their creation can fail.

use crate::error::{DecodeError, EncodeError, Result};

/// Adds a value.
pub(crate) fn push<T>(values: &mut Vec<T>, value: T) -> Result<()> {
    values.try_reserve(1).map_err(|_| DecodeError::OutOfMemory)?;
    values.push(value);
    Ok(())
}

/// Makes a vector longer. The memory that it may need is not touched before.
pub(crate) fn grow<T: Copy>(values: &mut Vec<T>, len: usize, value: T) -> Result<()> {
    if len > values.len() {
        values
            .try_reserve_exact(len - values.len())
            .map_err(|_| DecodeError::OutOfMemory)?;
        values.resize(len, value);
    }
    Ok(())
}

/// Adds the bytes of a slice.
pub(crate) fn append(values: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    values.try_reserve(bytes.len()).map_err(|_| DecodeError::OutOfMemory)?;
    values.extend_from_slice(bytes);
    Ok(())
}

/// Makes an empty vector with room for `len` values.
pub(crate) fn with_room<T>(len: usize) -> core::result::Result<Vec<T>, EncodeError> {
    let mut values = Vec::new();
    values.try_reserve_exact(len).map_err(|_| EncodeError::OutOfMemory)?;
    Ok(values)
}
