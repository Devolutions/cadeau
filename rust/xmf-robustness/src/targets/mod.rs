//! What is tested.

mod colors;
mod desktop;
mod encoder;
mod images;
mod media;
mod mp4;
mod mp4_builder;
mod mp4_encrypted;
mod mp4_file;
mod mp4_metadata;
mod mp4_segments;
mod mp4_writer;
mod readers;
mod redact;
mod remote;
mod repackage;
mod rewrite;
mod signature;
mod sound;
mod sound_headers;
mod still;
mod video;
mod webm;

use crate::{seeds, Target};

pub(crate) use mp4_builder::CODECS as BUILDER_CODECS;
pub(crate) use mp4_encrypted::Toy as ToyCipher;

/// All the targets.
pub static TARGETS: [Target; 47] = [
    Target::new("vp8", seeds::vp8, video::vp8),
    Target::new("vp9", seeds::vp9, video::vp9),
    Target::new("av1", seeds::av1, video::av1),
    Target::new("h264", seeds::h264, video::h264),
    Target::new("h264-low-delay", seeds::h264, video::h264_low_delay),
    Target::new("h264-formats", seeds::h264_formats, video::h264_formats),
    Target::new("h264-encoder", seeds::h264_encoder, encoder::h264),
    Target::new("h264-desktop", seeds::h264_desktop, desktop::desktop),
    Target::new("desktop-encoder", seeds::desktop_encoder, remote::encoder),
    Target::new("desktop-joiner", seeds::desktop_joiner, remote::joiner),
    Target::new("opus", seeds::opus, sound::opus),
    Target::new("vorbis", seeds::vorbis, sound::vorbis),
    Target::new("sound-headers", seeds::sound_headers, sound_headers::sound_headers),
    Target::new("colors", seeds::colors, colors::colors),
    Target::new("png", seeds::png, images::png),
    Target::new("bmp", seeds::bmp, images::bmp),
    Target::new("webp", seeds::webp, images::webp),
    Target::new("jpeg", seeds::jpeg, images::jpeg),
    Target::new("avif", seeds::avif, images::avif),
    Target::new("webm-reader", seeds::webm_reader, webm::reader),
    Target::new("webm-copy", seeds::webm_copy, webm::copy),
    Target::new("webm-edit", seeds::webm_edit, webm::edit),
    Target::new("webm-in-place", seeds::webm_in_place, webm::in_place),
    Target::new("webm-repair", seeds::webm_repair, webm::repair),
    Target::new("webm-live", seeds::webm_live, webm::live),
    Target::new("webm-encryption", seeds::webm_encryption, webm::encryption),
    Target::new("webm-signature", seeds::webm_signature, signature::signature),
    Target::new("webm-matroska", seeds::webm_matroska, webm::matroska),
    Target::new("mp4", seeds::mp4, mp4::mp4),
    Target::new("mp4-file", seeds::any_mp4, mp4_file::mp4_file),
    Target::new("mp4-copy", seeds::mp4_copies, mp4_file::mp4_copy),
    Target::new("mp4-edit", seeds::mp4_edits, mp4_file::mp4_edit),
    Target::new("mp4-builder", seeds::mp4_builder, mp4_builder::mp4_builder),
    Target::new("mp4-encrypted", seeds::mp4_encrypted, mp4_encrypted::mp4_encrypted),
    Target::new("mp4-segments", seeds::mp4_encrypted, mp4_segments::mp4_segments),
    Target::new("mp4-metadata", seeds::mp4_metadata, mp4_metadata::mp4_metadata),
    Target::new("matroska-extract", seeds::matroska_extract, webm::matroska_extract),
    Target::new("mp4-writer", seeds::mp4_writer, mp4_writer::mp4_writer),
    Target::new("media-preview", seeds::media_preview, media::preview),
    Target::new("media-pictures", seeds::media_pictures, media::pictures),
    Target::new("media-sound", seeds::media_sound, sound::media),
    Target::new("media-rewrite", seeds::media_rewrite, rewrite::rewrite),
    Target::new("media-redact", seeds::media_redact, redact::redact),
    Target::new("media-convert", seeds::media_convert, redact::convert),
    Target::new("media-still", seeds::media_still, still::still),
    Target::new("media-repackage", seeds::media_repackage, repackage::repackage),
    Target::new("media-readers", seeds::media_readers, readers::readers),
];
