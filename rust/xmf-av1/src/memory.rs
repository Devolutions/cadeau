//! Allocations that can fail, for what is as large as the pictures.

/// There is not enough memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutOfMemory;

/// One value in its own allocation.
pub type Boxed<T> = Box<[T; 1]>;

/// Makes place for more values.
pub fn reserve<T>(values: &mut Vec<T>, count: usize) -> Result<(), OutOfMemory> {
    values.try_reserve(count).map_err(|_| OutOfMemory)
}

/// Changes the number of values. The new ones are copies of `value`.
pub fn resize<T: Clone>(values: &mut Vec<T>, len: usize, value: T) -> Result<(), OutOfMemory> {
    let more = len.saturating_sub(values.len());
    values.try_reserve_exact(more).map_err(|_| OutOfMemory)?;
    values.resize(len, value);
    Ok(())
}

/// Replaces all values by copies of some others.
pub fn copy<T: Copy>(values: &mut Vec<T>, source: &[T]) -> Result<(), OutOfMemory> {
    values.clear();
    values.try_reserve_exact(source.len()).map_err(|_| OutOfMemory)?;
    values.extend_from_slice(source);
    Ok(())
}

/// Returns `len` copies of a value.
pub fn filled<T: Clone>(value: T, len: usize) -> Result<Vec<T>, OutOfMemory> {
    let mut values = Vec::new();
    resize(&mut values, len, value)?;
    Ok(values)
}

/// Moves a value to its own allocation.
pub fn boxed<T>(value: T) -> Result<Boxed<T>, OutOfMemory> {
    let mut values = Vec::new();
    values.try_reserve_exact(1).map_err(|_| OutOfMemory)?;
    values.push(value);
    // The vector has no other place, so nothing is allocated.
    values.try_into().map_err(|_| OutOfMemory)
}
