//! Vectors of four numbers.

use wide::f32x4;

/// The whole vectors of a slice.
#[inline]
pub(crate) fn as_vectors(values: &[f32]) -> &[[f32; 4]] {
    bytemuck::cast_slice(&values[..values.len() & !3])
}

/// The whole vectors of a slice.
#[inline]
pub(crate) fn as_vectors_mut(values: &mut [f32]) -> &mut [[f32; 4]] {
    let len = values.len() & !3;
    bytemuck::cast_slice_mut(&mut values[..len])
}

#[inline]
pub(crate) fn reverse(vector: f32x4) -> f32x4 {
    let [a, b, c, d] = vector.to_array();
    f32x4::new([d, c, b, a])
}
