//! Codecs of the recorder.

use xmf_record::Codec;

/// Returns the codec for a value of `XmfRecorderCodec`, or `None` if this library cannot encode with it.
pub(crate) fn codec_from_c(codec: u32) -> Option<Codec> {
    let codec = match codec {
        0 => Codec::Vp8,
        1 => Codec::Vp9,
        2 => Codec::Av1,
        3 => Codec::H264,
        _ => return None,
    };
    codec.video().is_supported().then_some(codec)
}
