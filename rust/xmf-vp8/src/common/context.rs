//! Context of the coefficients, from the neighbors of a macroblock.

/// Which blocks had coefficients, on an edge of a macroblock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct EdgeContext {
    pub(crate) y: [bool; 4],
    /// U then V.
    pub(crate) uv: [[bool; 2]; 2],
    pub(crate) y2: bool,
}

impl EdgeContext {
    /// Updates the context for a macroblock without coefficients.
    pub(crate) fn reset(&mut self, has_y2: bool) {
        *self = Self {
            // The next macroblock that has a Y2 block uses the context of the last one that had it.
            y2: self.y2 && !has_y2,
            ..Self::default()
        };
    }
}
