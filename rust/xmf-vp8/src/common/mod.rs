//! What the decoder and the encoder share: the format itself.

pub(crate) mod context;
pub(crate) mod edge_filter;
pub(crate) mod frame;
pub(crate) mod inter;
pub(crate) mod intra;
pub(crate) mod loop_filter;
pub(crate) mod memory;
pub(crate) mod modes;
pub(crate) mod predict;
pub(crate) mod quant;
pub(crate) mod rows;
#[cfg(target_feature = "simd128")]
pub(crate) mod simd128;
pub(crate) mod tables;
pub(crate) mod transform;
pub(crate) mod wavefront;

/// Largest number of threads that an encoder or a decoder uses.
pub(crate) const MAX_THREADS: usize = 8;

/// Whether the target can have threads. Without them, as in a browser, the compiler leaves out their code.
pub(crate) const HAS_THREADS: bool = cfg!(any(not(target_family = "wasm"), target_feature = "atomics"));
