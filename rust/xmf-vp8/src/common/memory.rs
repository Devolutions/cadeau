//! Vectors whose size depends on the pictures or on the number of threads, and whose creation can fail.

/// Returns `len` times `value`, or `None` if there is not enough memory.
pub(crate) fn filled<T: Clone>(value: T, len: usize) -> Option<Vec<T>> {
    let mut values = Vec::new();
    values.try_reserve_exact(len).ok()?;
    values.resize(len, value);
    Some(values)
}

/// Returns `len` items, or `None` if there is not enough memory for them or for what they own.
pub(crate) fn collected<T>(len: usize, items: impl IntoIterator<Item = Option<T>>) -> Option<Vec<T>> {
    let mut values = Vec::new();
    values.try_reserve_exact(len).ok()?;
    for item in items.into_iter().take(len) {
        values.push(item?);
    }
    Some(values)
}

/// Returns a copy, or `None` if there is not enough memory.
pub(crate) fn copied<T: Copy>(values: &[T]) -> Option<Vec<T>> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(values.len()).ok()?;
    copy.extend_from_slice(values);
    Some(copy)
}
