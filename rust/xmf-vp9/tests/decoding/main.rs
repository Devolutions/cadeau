//! Tests of the decoder on whole streams.
//!
//! Some tests need files that are not in the repository, and pass without doing anything if the variable that gives
//! their path is not set:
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
