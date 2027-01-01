//! Writes a movie as many small files for HLS and DASH, which any web server can send.

use std::io::{self, Read, Seek, Write};

use super::assemble::CueDecoder;
use super::fragments::Fragmenter;
use super::manifest::{encode_manifest, encode_master_playlist, encode_playlist, encode_webvtt, MediaTrack, Segment};
use super::movie::{Contents, Inputs, Movie, WriteError};
use super::{chapters, MediaKind};
use crate::boxes::{put_box, put_u32};
use crate::index::SampleCursor;

/// How to divide a movie into segments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SegmentOptions {
    /// Shortest duration of a segment, in nanoseconds. Those of a video end at the next key frame. It is 4 seconds by default, and at least 1 second
    /// for the sound.
    pub min_duration_ns: u64,
}

impl Default for SegmentOptions {
    fn default() -> Self {
        Self {
            min_duration_ns: 4_000_000_000,
        }
    }
}

/// Writes the start of a segment, which tells that it does not have the description of the tracks.
fn segment_type() -> Vec<u8> {
    let mut bytes = Vec::new();
    put_box(&mut bytes, *b"styp", |out| {
        out.extend_from_slice(b"msdh");
        put_u32(out, 0);
        out.extend_from_slice(b"msdhcmfs");
    });
    bytes
}

/// Creates a file, writes it, and closes it.
fn write_file<W: Write>(
    create: &mut impl FnMut(&str) -> io::Result<W>,
    name: &str,
    write: impl FnOnce(&mut W) -> Result<(), WriteError>,
) -> Result<(), WriteError> {
    let mut output = create(name).map_err(WriteError::Write)?;
    write(&mut output)?;
    output.flush().map_err(WriteError::Write)
}

fn write_text<W: Write>(
    create: &mut impl FnMut(&str) -> io::Result<W>,
    name: &str,
    text: &str,
) -> Result<(), WriteError> {
    write_file(create, name, |output| {
        output.write_all(text.as_bytes()).map_err(WriteError::Write)
    })
}

impl<R: Read + Seek> Movie<R> {
    /// Writes the movie as many small files for HLS and DASH. `create` makes each file, whose name has no folder. Returns the numbers of the
    /// tracks that are left out.
    ///
    /// Each track has its own files, in the format CMAF, which both protocols use. Players then only load what they play:
    ///
    /// - `video-init.mp4` describes the track, and `video-1.m4s`, `video-2.m4s` and so on have its packets. Those of the other tracks have names
    ///   such as `video2-1.m4s` and `audio-1.m4s`.
    /// - `text.vtt` has all the texts of a track, in WebVTT.
    /// - `manifest.mpd` is for DASH.
    /// - `main.m3u8` is for HLS, with a playlist for each track, such as `video.m3u8`. There is none for an encrypted movie, since HLS needs the address
    ///   of the key.
    ///
    /// The tracks that are left out are neither a video, nor a sound, nor a text that this crate can read, or they are empty, or
    /// they have the chapters.
    ///
    /// # Errors
    ///
    /// Fails when the input or an output fails, and for tracks that cannot be copied: see [`WriteError`].
    pub fn write_segments<W: Write>(
        &mut self,
        options: &SegmentOptions,
        mut create: impl FnMut(&str) -> io::Result<W>,
    ) -> Result<Vec<u32>, WriteError> {
        let Self { inputs, contents } = self;
        contents.prepare(inputs)?;
        contents.check(inputs.len())?;
        let chapters = chapters::track_ids(contents.tracks.iter().map(|track| &track.track));
        let mut left_out = Vec::new();
        let mut written: Vec<MediaTrack<'_>> = Vec::new();
        for (number, movie_track) in contents.tracks.iter().enumerate() {
            let track = &movie_track.track;
            let position = written.iter().filter(|other| other.track.kind == track.kind).count() + 1;
            let prefix = match track.kind {
                MediaKind::Video => "video",
                MediaKind::Audio => "audio",
                _ => "text",
            };
            let name = match position {
                1 => prefix.to_owned(),
                _ => format!("{prefix}{position}"),
            };
            let new = match track.kind {
                _ if movie_track.index.is_empty() || track.entries.is_empty() => None,
                // They would look like subtitles, or like another video when they are pictures.
                _ if chapters.contains(&track.id) && track.kind != MediaKind::Audio => None,
                MediaKind::Video | MediaKind::Audio => {
                    Some(contents.write_track_segments(inputs, number, name, options, &mut create)?)
                }
                _ => contents.write_texts(inputs, number, name, &mut create)?,
            };
            match new {
                Some(new) => written.push(new),
                None => left_out.push(track.id),
            }
        }
        if written.is_empty() {
            return Err(WriteError::NoPackets);
        }
        let is_encrypted = written.iter().any(|track| track.protection.is_some());
        if !is_encrypted {
            for track in &written {
                write_text(&mut create, &format!("{}.m3u8", track.name), &encode_playlist(track))?;
            }
            write_text(&mut create, "main.m3u8", &encode_master_playlist(&written))?;
        }
        write_text(&mut create, "manifest.mpd", &encode_manifest(&written))?;
        Ok(left_out)
    }
}

impl Contents {
    fn write_track_segments<R: Read + Seek, W: Write>(
        &self,
        inputs: &mut Inputs<R>,
        number: usize,
        name: String,
        options: &SegmentOptions,
        create: &mut impl FnMut(&str) -> io::Result<W>,
    ) -> Result<MediaTrack<'_>, WriteError> {
        let movie_track = &self.tracks[number];
        let mut fragmenter = Fragmenter::for_track(self, number, options.min_duration_ns);
        let start = fragmenter.encode_start()?;
        write_file(create, &format!("{name}-init.mp4"), |output| {
            output.write_all(&start).map_err(WriteError::Write)
        })?;
        let segment_type = segment_type();
        let mut segments = Vec::new();
        let mut starts_with_keyframes = true;
        while let Some(fragment) = fragmenter.next()? {
            let file = format!("{name}-{}.m4s", segments.len() + 1);
            write_file(create, &file, |output| {
                output.write_all(&segment_type).map_err(WriteError::Write)?;
                fragmenter.write(&fragment, inputs, output)
            })?;
            starts_with_keyframes &= fragment.starts_with_keyframe();
            segments.push(Segment {
                start: fragment.start(),
                duration: fragment.duration().max(1),
                len: fragment.len() + segment_type.len() as u64,
            });
        }
        let entries = self.output_entries(movie_track);
        Ok(MediaTrack {
            track: &movie_track.track,
            name,
            codec: entries[0].media_type_codec(),
            protection: entries.iter().find_map(super::SampleEntry::protection),
            segments,
            starts_with_keyframes,
        })
    }

    /// Writes all the texts of a track. Returns nothing if they cannot be read.
    fn write_texts<R: Read + Seek, W: Write>(
        &self,
        inputs: &mut Inputs<R>,
        number: usize,
        name: String,
        create: &mut impl FnMut(&str) -> io::Result<W>,
    ) -> Result<Option<MediaTrack<'_>>, WriteError> {
        let movie_track = &self.tracks[number];
        let (track, index) = (&movie_track.track, &movie_track.index);
        let entries = self.output_entries(movie_track);
        let codec = entries[0].codec();
        let Some(mut decoder) = CueDecoder::new(codec).filter(|_| !entries[0].is_encrypted()) else {
            return Ok(None);
        };
        let changes = self.changes();
        let position = movie_track.position(self.info.timescale);
        let mut cursor = SampleCursor::default();
        let mut cues = Vec::new();
        let mut buffer = Vec::new();
        let mut end = 0;
        let mut len = 0;
        for number_of_sample in 0.. {
            let Some(sample) = cursor.next(index) else {
                break;
            };
            match &changes[number] {
                Some(change) => change.read(&sample, number_of_sample, inputs, &mut buffer)?,
                None => inputs.read_to(sample.offset, sample.len.into(), &mut buffer)?,
            }
            let start = position.presentation_time(&sample);
            end = start.saturating_add(sample.duration.into());
            len += u64::from(sample.len);
            cues.append(&mut decoder.push(start, end, &buffer));
        }
        cues.append(&mut decoder.finish());
        write_text(create, &format!("{name}.vtt"), &encode_webvtt(track, codec, &cues))?;
        Ok(Some(MediaTrack {
            track,
            name,
            codec: "wvtt".to_owned(),
            protection: None,
            segments: vec![Segment {
                start: 0,
                duration: u64::try_from(end).unwrap_or(0).max(1),
                len,
            }],
            starts_with_keyframes: true,
        }))
    }
}
