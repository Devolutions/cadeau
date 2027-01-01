//! What replaces the sound decoders whose feature is off.

use core::convert::Infallible;

use xmf_webm::Track;

use crate::{DecodeError, Sound};

/// Same as the trait of the crates.
pub trait Sample {}

impl Sample for f32 {}
impl Sample for i16 {}

/// Has the functions of the decoders that [`AudioDecoder`](crate::AudioDecoder) uses. It cannot be created.
#[derive(Debug)]
pub(crate) struct AbsentDecoder(Infallible);

#[allow(dead_code, clippy::unused_self)] // Opus and Vorbis do not have the same functions.
impl AbsentDecoder {
    pub(crate) const MAX_PACKET_LEN: usize = 0;

    /// As for Opus.
    pub(crate) fn from_track(_: &[u8]) -> Result<Self, DecodeError> {
        Err(DecodeError::NOT_IN_BUILD)
    }

    /// As for Vorbis.
    pub(crate) fn new(_: &[u8], _: u64) -> Result<Self, DecodeError> {
        Err(DecodeError::NOT_IN_BUILD)
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        match self.0 {}
    }

    pub(crate) fn channels(&self) -> usize {
        match self.0 {}
    }

    pub(crate) fn max_packet_len(&self) -> usize {
        match self.0 {}
    }

    pub(crate) fn decode<S>(&mut self, _: &[u8], _: u64, _: i64, _: &mut [S]) -> Result<Sound, DecodeError> {
        match self.0 {}
    }

    pub(crate) fn reset(&mut self) {
        match self.0 {}
    }
}

/// Replaces the one of Opus: any sound may be heard.
#[derive(Debug)]
#[allow(dead_code)] // Not used without Vorbis only.
pub(crate) struct SoundMeter;

#[allow(dead_code, clippy::unused_self)] // Same functions as the one of Opus.
impl SoundMeter {
    pub(crate) fn new(_: &Track) -> Self {
        Self
    }

    pub(crate) fn peak(&mut self, _: &[u8]) -> Option<u16> {
        None
    }
}

/// Replaces the one of Opus, to silence sound: no packet can be read.
#[allow(dead_code)] // Not used without Vorbis only.
pub(crate) fn packet_len(_: &[u8]) -> Result<usize, DecodeError> {
    Err(DecodeError::NOT_IN_BUILD)
}

/// Replaces the one of Opus, to silence sound: no header can be read.
#[allow(dead_code)] // Not used without Vorbis only.
pub(crate) struct StreamHeader;

#[allow(dead_code)] // Same functions as the one of Opus.
impl StreamHeader {
    pub(crate) fn parse(_: &[u8]) -> Option<Self> {
        None
    }
}
