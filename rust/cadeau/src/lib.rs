#![doc = include_str!("../README.md")]
#![cfg_attr(docsrs, feature(doc_auto_cfg))]

#[cfg(test)]
use {ebml_iterable as _, webm_iterable as _};

#[cfg(feature = "xmf")]
pub mod xmf;

/// Compiles the Rust code of the guide. The package does not have this file, and does not need it.
#[cfg(all(doctest, feature = "xmf"))]
#[doc = include_str!("../../../docs/guide.md")]
struct Guide;
