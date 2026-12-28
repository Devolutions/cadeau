//! Tests of the public API.

#[cfg(windows)]
use windows_sys as _; // Only used by the library.

mod behavior;
mod deadline;
mod model;
mod pipes;
mod random;
mod reference;
mod threads;
