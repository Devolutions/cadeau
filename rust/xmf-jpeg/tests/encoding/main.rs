//! Encodes pictures.
//!
//! Some tests need libjpeg-turbo 3.2.2 and only run on request:
//!
//! ```powershell
//! $env:JPEG_REFERENCE_LIBRARY = 'C:\path\to\turbojpeg.dll'
//! cargo test --release -p xmf-jpeg --test encoding -- --include-ignored
//! ```

#![allow(unused_crate_dependencies)] // The library's dependencies are visible here too.

mod files;
mod reference;
#[path = "../support/mod.rs"]
mod support;
