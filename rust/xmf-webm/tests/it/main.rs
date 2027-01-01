//! Tests of the public API, with files generated on the fly.

#[cfg(feature = "matroska")]
use xmf_bitstream as _; // Only used by the library.

mod av1;
mod complete;
mod contents;
mod convert;
mod copy;
mod corrupted;
mod details;
mod ebml;
mod edit;
mod encoding;
mod encryption;
mod event_list;
mod files;
mod in_place;
mod live;
mod matroska;
mod mux;
mod options;
mod other_sound;
mod picture_order;
mod reader;
mod reference;
mod remux;
mod reordered;
mod repair;
mod retry;
mod shorten;
mod signature;
mod text;
mod vp9;

#[cfg(feature = "matroska")]
use xmf_bitstream as _; // Only used by the library.
