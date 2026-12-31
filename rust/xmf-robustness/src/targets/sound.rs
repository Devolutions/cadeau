//! The Opus decoder, with sequences of packets.

use xmf_opus::{packet_len, Channels, DecodeError, Decoder, SampleRate, StreamHeader};

use crate::input::{Input, Packets};

const RATES: [SampleRate; 5] = [
    SampleRate::Hz8000,
    SampleRate::Hz12000,
    SampleRate::Hz16000,
    SampleRate::Hz24000,
    SampleRate::Hz48000,
];

/// 120 ms, in units of 2.5 ms.
const MAX_UNITS: usize = 48;

pub(crate) fn opus(data: &[u8]) {
    let mut input = Input(data);
    let options = input.byte();
    let rate = RATES[usize::from(options >> 1) % RATES.len()];
    let channels = if options & 1 == 0 {
        Channels::Mono
    } else {
        Channels::Stereo
    };
    let header = StreamHeader::parse(input.take(19));
    let new = || {
        let mut decoder = Decoder::new(rate, channels);
        decoder.set_gain(header.map_or(0, |header| header.gain));
        decoder.set_phase_inversion_disabled(options & 0x80 != 0);
        decoder
    };
    if let Some(header) = header {
        assert_eq!(StreamHeader::parse(&header.to_bytes()), Some(header));
        let _ = header.codec_delay_ns();
    }

    let unit = rate.hertz() / 400;
    let mut decoder = new();
    let mut after_reset = None;
    let mut shorts = vec![0i16; MAX_UNITS * unit * channels.count()];
    let mut floats = vec![0f32; MAX_UNITS * unit * channels.count()];
    for (kind, packet) in Packets(input) {
        // Often the whole buffer, or any length.
        let len = match kind >> 4 {
            0..=11 => MAX_UNITS * unit,
            12 => usize::from(kind & 15) * unit,
            _ => packet.len() * 7 % (MAX_UNITS * unit),
        };
        let len = len * channels.count();
        let result = match kind % 8 {
            0..=2 => decoder.decode(packet, &mut shorts[..len]),
            3 | 4 => decoder.decode(packet, &mut floats[..len]),
            5 => decoder.decode_lost(&mut floats[..len]),
            6 => decoder.decode_correction(packet, &mut floats[..len]),
            _ => {
                decoder.reset();
                after_reset = Some(new());
                Ok(0)
            }
        };
        if let Ok(count) = result {
            assert!(count * channels.count() <= len);
            assert!(floats[..len].iter().all(|sample| sample.is_finite()));
            if kind % 8 < 5 && !packet.is_empty() {
                let expected = packet_len(packet).expect("the packet was decoded");
                assert_eq!(count * 48_000, expected * rate.hertz());
            }
        }
        if len == shorts.len() && kind % 8 < 5 {
            assert_ne!(
                result,
                Err(DecodeError::BufferTooSmall),
                "with room for the longest packet"
            );
        }
        // A reset decoder is like a new one.
        if let (Some(other), 0..=2) = (&mut after_reset, kind % 8) {
            let mut others = vec![0i16; len];
            assert_eq!(other.decode(packet, &mut others), result);
            if let Ok(count) = result {
                let len = count * channels.count();
                assert_eq!(others[..len], shorts[..len]);
            }
        } else if kind % 8 != 7 {
            after_reset = None;
        }
    }
}
