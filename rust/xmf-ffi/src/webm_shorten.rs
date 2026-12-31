//! See `XmfWebMShorten.h`.

use core::ffi::{c_char, c_int};
use core::ptr;
use std::collections::BTreeMap;

use xmf_opus::{Channels, Decoder, SampleRate, StreamHeader};
use xmf_webm::{shorten_file, CodecId, Packet, Part, Track};

use crate::video_decoder::ChangeDetector;
use crate::webm_edit::to_edit_code;
use crate::webm_repair::video_codec;
use crate::webm_types::{ERROR_ARGUMENT, ERROR_INTERNAL};
use crate::{guard, path};

const QUIET_SOUND: u32 = 1;

/// Largest sample that counts as silence. After some sounds, a decoder never gives exactly 0 again.
const MAX_SILENT_SAMPLE: u16 = 1;

/// Largest sample that counts as silence with [`QUIET_SOUND`]: -60 dB of the largest one.
const MAX_QUIET_SAMPLE: u16 = 32;

/// Samples of each channel in the longest packet, 120 ms at 48 kHz.
const MAX_PACKET_LEN: usize = 5760;

/// Part of a recording.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XmfWebMPart {
    pub start: u64,
    pub end: u64,
}

/// Decodes the packets of all the tracks, to know which ones can be left out.
struct Activity {
    max_silent_sample: u16,
    pictures: BTreeMap<u8, ChangeDetector>,
    sounds: BTreeMap<u8, SoundMeter>,
}

struct SoundMeter {
    decoder: Decoder,
    channels: usize,
    samples: Vec<i16>,
}

impl Activity {
    fn new(max_silent_sample: u16) -> Self {
        Self {
            max_silent_sample,
            pictures: BTreeMap::new(),
            sounds: BTreeMap::new(),
        }
    }

    /// Returns `true` when in doubt.
    fn is_active(&mut self, track: &Track, packet: &Packet<'_>) -> bool {
        let number = packet.frame.track.get();
        if track.codec_id == CodecId::Opus {
            let meter = self.sounds.entry(number).or_insert_with(|| SoundMeter::new(track));
            return meter
                .peak(packet.frame.data)
                .map_or(true, |peak| peak > self.max_silent_sample);
        }
        // The additions can be the transparency, which is not decoded.
        let Some(codec) = video_codec(track).filter(|_| packet.additions.is_empty()) else {
            return true;
        };
        let detector = self.pictures.entry(number);
        let detector = detector.or_insert_with(|| ChangeDetector::new(codec));
        detector.is_changed(packet.frame.data)
    }
}

impl SoundMeter {
    fn new(track: &Track) -> Self {
        let header = track.codec_private.as_deref().and_then(StreamHeader::parse);
        let channels = header.map_or(Channels::Stereo, |header| header.channels);
        let mut decoder = Decoder::new(SampleRate::Hz48000, channels);
        decoder.set_gain(header.map_or(0, |header| header.gain));
        Self {
            decoder,
            channels: channels.count(),
            samples: vec![0; MAX_PACKET_LEN * channels.count()],
        }
    }

    /// Returns the largest sample of a packet, or `None` if it cannot be decoded.
    fn peak(&mut self, packet: &[u8]) -> Option<u16> {
        let len = self.decoder.decode(packet, &mut self.samples).ok()?;
        let samples = self.samples.get(..len * self.channels)?;
        Some(samples.iter().map(|sample| sample.unsigned_abs()).max().unwrap_or(0))
    }
}

/// Copies a file with shorter still parts. Returns the number of parts that were removed or an error, which is negative.
///
/// # Safety
///
/// The paths must be null or null-terminated strings. `removed` must be null, or writable for `capacity` values.
#[no_mangle]
pub unsafe extern "C" fn XmfWebM_ShortenFile(
    input_path: *const c_char,
    output_path: *const c_char,
    max_pause: u64,
    flags: u32,
    removed: *mut XmfWebMPart,
    capacity: u32,
) -> c_int {
    let result = guard(Err(ERROR_INTERNAL), || {
        if flags & !QUIET_SOUND != 0 || max_pause == 0 || (removed.is_null() && capacity != 0) {
            return Err(ERROR_ARGUMENT);
        }
        // SAFETY: Same contract.
        let input = unsafe { path::from_c(input_path) }.ok_or(ERROR_ARGUMENT)?;
        // SAFETY: Same contract.
        let output = unsafe { path::from_c(output_path) }.ok_or(ERROR_ARGUMENT)?;
        let mut activity = Activity::new(if flags & QUIET_SOUND == 0 {
            MAX_SILENT_SAMPLE
        } else {
            MAX_QUIET_SAMPLE
        });
        let is_active = |track: &Track, packet: Packet<'_>| activity.is_active(track, &packet);
        shorten_file(input, output, max_pause, is_active).map_err(|error| to_edit_code(&error))
    });
    let parts: Vec<Part> = match result {
        Ok(parts) => parts,
        Err(code) => return code,
    };
    if !removed.is_null() {
        let capacity = usize::try_from(capacity).unwrap_or(usize::MAX);
        for (index, part) in parts.iter().take(capacity).enumerate() {
            let part = XmfWebMPart {
                start: part.start_ns,
                end: part.end_ns,
            };
            // SAFETY: The index is below `capacity`.
            let place = unsafe { removed.add(index) };
            // SAFETY: The caller guarantees that it is writable.
            unsafe { ptr::write(place, part) };
        }
    }
    c_int::try_from(parts.len()).unwrap_or(c_int::MAX)
}
