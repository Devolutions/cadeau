//! Tests of the decoder on whole streams.
//!
//! A test is ignored because it needs files that are not in the repository. `XMF_AV1_VECTORS` gives the folder of the
//! libaom test vectors: `.ivf` files, each with a `.md5` file. They come from
//! `https://storage.googleapis.com/aom-test-data/`. Prefer `cargo test --release` for them.

mod conformance;
mod damaged;
mod media;
mod output;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use xmf_vp9 as _; // Used by an example.
use {bytemuck as _, wide as _}; // Used by the library.
