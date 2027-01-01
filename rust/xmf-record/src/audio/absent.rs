//! What replaces the encoder in a build without Opus. No sound can be recorded.

use core::convert::Infallible;

use xmf_webm::Track;

use super::{AudioConfig, AudioFormat, SoundPacket};

/// It cannot be created.
pub(crate) struct SoundEncoder(Infallible);

impl SoundEncoder {
    pub(crate) fn new(_: AudioConfig) -> Option<Self> {
        None
    }

    pub(crate) fn format(&self) -> AudioFormat {
        match self.0 {}
    }

    pub(crate) fn track(&self) -> Track {
        match self.0 {}
    }

    pub(crate) fn pop_packet(&mut self) -> Option<SoundPacket> {
        match self.0 {}
    }

    pub(crate) fn next_timestamp_ns(&self) -> u64 {
        match self.0 {}
    }

    pub(crate) fn end_ms(&self) -> i64 {
        match self.0 {}
    }

    pub(crate) fn push(&mut self, _: &[u8], _: i64, _: impl FnMut(&mut Self)) {
        match self.0 {}
    }

    pub(crate) fn fill_until(&mut self, _: i64) {
        match self.0 {}
    }

    pub(crate) fn finish(&mut self, _: i64) {
        match self.0 {}
    }
}
