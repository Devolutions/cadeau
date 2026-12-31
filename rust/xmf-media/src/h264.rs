use std::collections::VecDeque;

use crate::DecodeError;

/// H.264 cannot have more pictures that wait for an earlier one.
const MAX_WAITING_TIMES: usize = 16;

/// H.264 decoder that gives the time of each picture. The pictures can come in another order than their packets.
#[derive(Debug)]
pub(crate) struct H264Decoder {
    decoder: xmf_h264::Decoder,
    /// Times of the packets whose picture is not ready.
    waiting_times: Vec<u64>,
    /// Pictures that the caller did not take yet, with their times.
    ready: VecDeque<(xmf_h264::Frame, u64)>,
}

impl H264Decoder {
    /// `configuration` is empty for packets with start codes.
    pub(crate) fn new(config: xmf_h264::DecoderConfig, configuration: &[u8]) -> Result<Self, DecodeError> {
        let mut decoder = xmf_h264::Decoder::new(config);
        if !configuration.is_empty() {
            decoder.configure(configuration)?;
        }
        Ok(Self {
            decoder,
            waiting_times: Vec::new(),
            ready: VecDeque::new(),
        })
    }

    pub(crate) fn decode(&mut self, packet: &[u8], time_ns: u64) -> Result<(), DecodeError> {
        self.ready.clear();
        let result = self.decoder.decode(packet);
        if result.is_ok() {
            self.waiting_times.push(time_ns);
        }
        self.take_ready(time_ns);
        if result.is_err() {
            // Nothing waits any more: the decoder gave all the pictures before the damaged one.
            self.waiting_times.clear();
        } else if self.waiting_times.len() > MAX_WAITING_TIMES {
            // There was a packet without a picture.
            self.take_time();
        }
        Ok(result?)
    }

    pub(crate) fn flush(&mut self) {
        self.decoder.flush();
        let last_time = self.waiting_times.iter().copied().max().unwrap_or(0);
        self.take_ready(last_time);
        self.waiting_times.clear();
    }

    pub(crate) fn next_frame(&mut self) -> Option<(xmf_h264::Frame, u64)> {
        self.ready.pop_front()
    }

    /// Takes the pictures that are ready. The time of the packet is for those that have no other time.
    fn take_ready(&mut self, time_ns: u64) {
        while let Some(frame) = self.decoder.next_frame() {
            let time_ns = self.take_time().unwrap_or(time_ns);
            self.ready.push_back((frame, time_ns));
        }
    }

    /// Takes the smallest time.
    fn take_time(&mut self) -> Option<u64> {
        let times = self.waiting_times.iter().enumerate();
        let (index, _) = times.min_by_key(|(_, time_ns)| **time_ns)?;
        Some(self.waiting_times.remove(index))
    }
}
