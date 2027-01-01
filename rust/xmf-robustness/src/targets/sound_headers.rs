//! Headers of the sounds that are only copied.

use xmf_bitstream::{aac, ac3, alac, dts, flac, mlp, mpeg_audio, Sound};

/// The first byte is the codec, the second one is the length of the settings of the decoder, and a packet comes after them.
pub(crate) fn sound_headers(input: &[u8]) {
    let &[codec, config_len, ref rest @ ..] = input else {
        return;
    };
    let (config, packet) = rest.split_at(usize::from(config_len).min(rest.len()));
    let sound = match codec % 7 {
        0 => aac::Config::parse(config).map(|config| config.sound()),
        1 => mpeg_audio::Header::parse(packet).map(|header| header.sound),
        2 => ac3::sound(packet),
        3 => dts::sound(packet),
        4 => flac::StreamInfo::parse(config).and_then(|info| info.sound(packet)),
        5 => alac::Config::parse(config).map(|config| config.sound(packet)),
        _ => match *config {
            [a, b, c, d, ..] => mlp::sound(u32::from_be_bytes([a, b, c, d])),
            _ => None,
        },
    };
    if let Some(Sound { sample_rate, samples }) = sound {
        assert_ne!(sample_rate, 0, "the rate is needed for the duration");
        // Only a packet of E-AC-3 has several frames, and the settings of ALAC can have any length.
        assert!(
            samples <= 65_536 || codec % 7 == 2 || codec % 7 == 5,
            "{samples} samples"
        );
    }
}
