//! Names of the codecs in JavaScript.

use xmf_media::VideoCodec;

use crate::Error;

/// Returns the name of a codec for a page.
#[must_use]
pub fn video_codec_name(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::Vp8 => "vp8",
        VideoCodec::Vp9 => "vp9",
        VideoCodec::Av1 => "av1",
        VideoCodec::H264 => "h264",
        _ => "",
    }
}

/// Returns the codec that has a name.
///
/// # Errors
///
/// Fails if no codec has it.
pub fn video_codec(name: &str) -> Result<VideoCodec, Error> {
    [VideoCodec::Vp8, VideoCodec::Vp9, VideoCodec::Av1, VideoCodec::H264]
        .into_iter()
        .find(|codec| video_codec_name(*codec) == name)
        .ok_or(Error::InvalidArgument("the codec must be vp8, vp9, av1 or h264"))
}
