//! Encoder of sound.

use std::collections::VecDeque;

use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::JsError;

use crate::encode_sound::SoundEncoder;

/// Encodes sound at 48 kHz with Opus.
///
/// Each packet has 20 ms. The first one starts at 0, and a decoder removes what `header` tells from its start.
#[wasm_bindgen(js_name = SoundEncoder)]
#[derive(Debug)]
pub struct JsSoundEncoder {
    encoder: SoundEncoder,
    packets: VecDeque<Vec<u8>>,
}

#[wasm_bindgen(js_class = SoundEncoder)]
impl JsSoundEncoder {
    /// There are one or two channels. The bitrate is in bits per second, and is 32000 for each channel by default.
    #[wasm_bindgen(constructor)]
    pub fn new(channels: u32, bitrate: Option<u32>) -> Result<JsSoundEncoder, JsError> {
        Ok(Self {
            encoder: SoundEncoder::new(channels, bitrate)?,
            packets: VecDeque::new(),
        })
    }

    /// The header that a decoder and a file need, which starts with "`OpusHead`".
    #[wasm_bindgen(getter)]
    pub fn header(&self) -> Vec<u8> {
        self.encoder.header()
    }

    /// Encodes samples from -1 to 1, where the channels alternate. Then, `nextPacket` gives the packets that are complete.
    pub fn encode(&mut self, samples: &[f32]) -> Result<(), JsError> {
        self.packets.extend(self.encoder.encode(samples)?);
        Ok(())
    }

    /// Encodes the last samples, with silence after them. Then, the encoder can start again.
    pub fn finish(&mut self) -> Result<(), JsError> {
        self.packets.extend(self.encoder.finish()?);
        Ok(())
    }

    /// Returns the next packet, or `undefined` if there is none.
    #[wasm_bindgen(js_name = nextPacket)]
    pub fn next_packet(&mut self) -> Option<Vec<u8>> {
        self.packets.pop_front()
    }
}
