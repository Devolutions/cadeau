//! Tests of the decoder on whole streams.
//!
//! Some tests are ignored because they need files that are not in the repository. A variable gives their path:
//!
//! - `XMF_VP9_VECTORS`: folder of the libvpx test vectors: `.webm` and `.ivf` files, each with a `.md5` file, or with a
//!   `.res` file for the invalid ones. They come from `https://storage.googleapis.com/downloads.webmproject.org/test/vpx/`.
//!   Prefer `cargo test --release` for them.
//! - `XMF_REFERENCE_LIBRARY`: path of an `xmf.dll` that uses libvpx.

mod conformance;
mod craft;
mod damaged;
mod media;
mod output;
mod reference;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use safe_arch as _;
use {bytemuck as _, wide as _, xmf_threads as _, xmf_vp9_avx2 as _}; // Used by the library.
