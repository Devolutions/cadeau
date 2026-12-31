//! Calls the functions of the codecs as C code does.

#![allow(unused_crate_dependencies)]
#![allow(clippy::unwrap_used)]
#![allow(clippy::undocumented_unsafe_blocks)] // The pointers are valid: `session` owns them.
#![allow(clippy::multiple_unsafe_ops_per_block)]

mod functions;
mod interface;
mod reference;
mod session;
mod transparency;
