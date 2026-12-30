//! Reads the test vectors.

use std::path::{Path, PathBuf};

use xmf_opus::{Channels, SampleRate};

pub(crate) const RATES: [SampleRate; 5] = [
    SampleRate::Hz48000,
    SampleRate::Hz24000,
    SampleRate::Hz16000,
    SampleRate::Hz12000,
    SampleRate::Hz8000,
];
pub(crate) const CHANNELS: [Channels; 2] = [Channels::Mono, Channels::Stereo];

/// The most samples of a packet, for one channel at 48 kHz.
pub(crate) const MAX_PACKET_LEN: usize = 5760;

pub(crate) struct Packet {
    pub(crate) data: Vec<u8>,
    /// The state of the entropy coder at the end.
    pub(crate) final_range: u32,
}

/// Reads the format of `opus_demo`.
pub(crate) fn read_packets(path: &Path) -> Vec<Packet> {
    let file = std::fs::read(path).expect("readable file");
    let mut rest = &file[..];
    let mut packets = Vec::new();
    while rest.len() >= 8 {
        let number = |at: usize| u32::from_be_bytes(rest[at..at + 4].try_into().expect("four bytes"));
        let len = number(0) as usize;
        packets.push(Packet {
            data: rest[8..8 + len].to_vec(),
            final_range: number(4),
        });
        rest = &rest[8 + len..];
    }
    packets
}

pub(crate) fn vectors() -> Vec<PathBuf> {
    let folder = std::env::var_os("XMF_OPUS_VECTORS").expect("XMF_OPUS_VECTORS gives the folder of the test vectors");
    (1..=12)
        .map(|i| Path::new(&folder).join(format!("testvector{i:02}.bit")))
        .collect()
}

/// Random numbers that are always the same.
pub(crate) struct Random(pub(crate) u64);

impl Random {
    pub(crate) fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as u32
    }

    pub(crate) fn below(&mut self, end: u32) -> u32 {
        self.next() % end
    }

    /// Changes some bytes, or the length.
    pub(crate) fn damage(&mut self, data: &mut Vec<u8>) {
        if self.below(4) == 0 {
            data.truncate(self.below(data.len() as u32 + 1) as usize);
        }
        for _ in 0..self.below(4) {
            if !data.is_empty() {
                let at = self.below(data.len() as u32) as usize;
                data[at] = self.next() as u8;
            }
        }
    }
}
