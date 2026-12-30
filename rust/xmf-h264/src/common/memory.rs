//! Vectors as large as the pictures, whose creation can fail.

/// Returns `len` times `value`, or `None` if there is not enough memory.
pub(crate) fn filled<T: Clone>(value: T, len: usize) -> Option<Vec<T>> {
    let mut values = Vec::new();
    values.try_reserve_exact(len).ok()?;
    values.resize(len, value);
    Some(values)
}
