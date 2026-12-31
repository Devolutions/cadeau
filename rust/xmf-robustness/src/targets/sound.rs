//! The decoders of sound, with sequences of packets.

use xmf_media::{AudioCodec, AudioDecoder};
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

/// Sequences of Vorbis packets, after the headers.
pub(crate) fn vorbis(data: &[u8]) {
    let mut input = Input(data);
    let len = input.u16();
    let headers = input.take(len.into());
    let Ok(mut decoder) = xmf_vorbis::Decoder::new(headers) else {
        return;
    };
    let channels = decoder.channels();
    let max_len = decoder.max_packet_len();
    assert!((1..=xmf_vorbis::MAX_CHANNELS).contains(&channels) && max_len <= 4096);
    let mut shorts = vec![0i16; max_len * channels];
    let mut floats = vec![0f32; max_len * channels];
    // The last packet that was decoded, which is all that the decoder knows.
    let mut previous: Option<&[u8]> = None;
    for (kind, packet) in Packets(input) {
        if kind % 16 == 15 {
            decoder.reset();
            previous = None;
        }
        let expected = decoder.packet_len(packet);
        let _ = (decoder.block_len(packet), decoder.nominal_len(packet));
        // Often the whole buffer, or any length.
        let len = match kind >> 4 {
            0..=13 => shorts.len(),
            _ => packet.len() * 7 % shorts.len(),
        };
        let result = if kind % 2 == 0 {
            decoder.decode(packet, &mut shorts[..len])
        } else {
            decoder.decode(packet, &mut floats[..len])
        };
        if len == shorts.len() {
            assert_eq!(result, expected);
        }
        let Ok(count) = result else { continue };
        assert!(count * channels <= len);
        if kind % 16 < 4 && kind % 2 == 0 {
            // Nothing else than the previous packet matters.
            let mut other = xmf_vorbis::Decoder::new(headers).expect("the headers were valid");
            let mut others = vec![0i16; shorts.len()];
            if let Some(previous) = previous {
                other.decode(previous, &mut others).expect("the packet was decoded");
            }
            assert_eq!(other.decode(packet, &mut others), Ok(count));
            assert!(
                others[..count * channels] == shorts[..count * channels],
                "other samples"
            );
        }
        previous = Some(packet);
    }
}

/// Packets of a WebM track of Opus or Vorbis, with their times.
pub(crate) fn media(data: &[u8]) {
    let mut input = Input(data);
    let codec = if input.byte() % 2 == 0 {
        AudioCodec::Opus
    } else {
        AudioCodec::Vorbis
    };
    let delay_ns = input.time_ns();
    let len = input.u16();
    let private = input.take(len.into());
    let new = || AudioDecoder::new(codec, private, delay_ns);
    let (Ok(mut decoder), Ok(mut other)) = (new(), new()) else {
        assert!(new().is_err());
        return;
    };
    assert!(decoder.sample_rate() > 0 && decoder.channels() > 0);
    let len = decoder.max_packet_len() * decoder.channels();
    let (mut shorts, mut floats) = (vec![0i16; len], vec![0f32; len]);
    let mut time_ns = 0u64;
    for (kind, packet) in Packets(input) {
        match kind % 32 {
            31 => time_ns = u64::MAX - u64::from(kind),
            30 => time_ns = 0,
            29 => {
                decoder.reset();
                other.reset();
            }
            step => time_ns = time_ns.saturating_add(u64::from(step) * 5_000_000),
        }
        let discard_ns = match kind >> 5 {
            0..=4 => 0,
            5 => 3_000_000,
            6 => i64::MIN,
            _ => i64::MAX,
        };
        let sound = decoder.decode(packet, time_ns, discard_ns, &mut shorts);
        // The type of the samples does not change the rest.
        assert_eq!(sound, other.decode(packet, time_ns, discard_ns, &mut floats));
        if let Ok(sound) = sound {
            assert!(sound.len <= decoder.max_packet_len());
        }
    }
}
