# MP4 files of XMF

This crate writes MP4 files with one H.264 track, and repairs the ones that were interrupted. It has no dependency and
no `unsafe` code. Its API follows `xmf-webm`.

## Files

While recording to a seekable output, or for ever on an output that cannot seek:

```
ftyp
free            16 bytes, only in a seekable output
moov            description of the video, without any sample
moof mdat       a fragment: a few consecutive frames with their own index
moof mdat
...
```

After `finalize`, on a seekable output:

```
ftyp
mdat            the former free box. It now covers the first moov and all the fragments
moov            index of all the frames, which points into the fragments
```

Players then see a plain MP4 file: this is the "hybrid MP4" of OBS. No frame is copied, and only the 16 bytes
of the free box change at the start. `remux_file` and `Recording::remux` write `ftyp`, `moov` and `mdat`, in this order, so that a
player can start before it has the whole file.

## Interrupted recordings

| Interruption | Result |
|---|---|
| Between two fragments | A fragmented file. The frames that were not written yet are lost: one second or 1 MiB by default |
| In a fragment | Same, and `remux_file` keeps the frames of this fragment that are complete |
| During `finalize` | All the frames can be read |
| A finished file is cut | The fragments are found in the `mdat` |

`finalize` writes in this order, with a flush after each step:

1. The index, as a `free` box that players skip. An incomplete one is at the end of the file, where it does no harm.
2. The type of this box, which becomes `moov`. Players use either this one or the first one.
3. The size of the media data, in the unused part of the first `free` box.
4. The first 8 bytes of this box: a size of 1, which means that the size is in the next 8 bytes, and the type `mdat`.

The tests stop at each byte of each of these writes. They also keep the last step without the first two, as a power
failure could do, since the crate does not call `fsync`: it only knows `Write` and `Seek`.

## Decisions

- **Time scale: 90000.** Milliseconds, the 90 kHz clock, and 24, 25, 30, 50, 60 and 30000/1001 frames per second are
  exact. Each timestamp is rounded to the nearest unit from the start of the recording, so that errors do not add up.
- **Times start at zero** with the first frame, whatever its timestamp is.
- **Durations.** A frame lasts until the next one. The last one lasts until the time given to `finalize_at`, or as long as
  the previous one, up to 100 ms. As a consequence, a fragment is only written when the next frame comes.
- **Still screen.** When the encoder has nothing to encode, the last frames wait in memory. A recorder should then call
  `flush_until` with the current time.
- **Timestamps that do not increase** are errors, and the frame is ignored. Since the next frames depend on it, a recorder
  should correct the time *before* it encodes: for instance, the previous timestamp plus one millisecond. Timestamps that
  increase by less than a unit are accepted, and moved by a few microseconds.
- **More than 6 hours between two frames** is an error, because players read durations as signed 32-bit integers.
- **Each key frame has its parameter sets**, even if they are also in the sample entry. They are about 40 bytes. When they
  change later in the file, a player that goes back to an earlier key frame needs the previous ones again: without them,
  Chrome stops with an error. The standard wants them only in the sample entry for `avc1`, but FFmpeg keeps them too when
  it copies a stream, so players know such files.
- **`avc1`, and `avc3` when the parameter sets change** (a new size, for instance):
  - a finished or repaired file then has a single `avc3` entry, which allows this;
  - fragments cannot know the future, so they are in an `avc1` track, which all the players that were tested accept;
  - a live stream also gets a new `moov` before the fragment, as Media Source Extensions want. Other players ignore it.

  The other solution, one `avc1` entry for each set, is a valid file too, but FFmpeg and Chrome give the shape of the last
  one to the pixels of all of them: 1280x720 was shown as 1365x720.
- **Width and height** come from the caller, or else from the sequence parameter set, without the padding.
- **Colours** go in a `colr` box of type `nclx`, before anything that the frames say.
- **Access unit delimiters and filler data are dropped.** They are useless in a file. Everything else is kept.
- **No `mfra` in live streams.** It would grow for ever, a viewer never sees it, and `remux_file` does better on a stream
  that was saved.
- **64 bits.** The `mdat` of a finished file always has a 64-bit size. `co64` and version 1 of `mvhd`, `tkhd` and `mdhd`
  are only used when needed: above 4 GiB, and above 13 hours.
- **Codecs.** `codec.rs` has all that depends on the codec: a variant of `Codec` and of `Packager`, which turns frames into
  samples and gives the sample entry. The repair copies sample entries as they are; it only needs `Codec::from_format`,
  and a way to unpack samples for `Frames`. An audio track needs a second `TrackHeader`, `SampleIndex` and `traf`;
  `MovieHeader` and `Frame` are `non_exhaustive` for this.

## Limits

- Memory: the current fragment, and the index of a seekable output, which is 4 bytes per frame, 8 more when the duration
  changes, 4 more for a key frame, and 24 per fragment. 10 hours at 30 frames per second make an index of 4.5 MB.
- 2^26 frames in a file (12 days at 60 frames per second), 1 GiB in a frame, 31 sequence and 255 picture parameter sets.
- No reordered frames (B frames), audio, encryption, dates or metadata.
- The repair also reads plain and fragmented files from other writers, with these limits. It copies the first video track
  only, and ignores edit lists.
- Reading untrusted files: sizes are checked before memory is reserved for them, and the frames cannot be larger than the
  file in total, so that time and memory are proportional to its size. What follows damaged data is ignored.

## Verification

Tests have their own box reader, and compare each frame found through the index with the one that was written. The real
stream is `Static.264` from the tests of openh264 (`tests/data/LICENSE-openh264`). The test with 4.4 GB of frames takes a
minute without optimizations, so it only runs with `cargo test --release`.

These files were checked by hand in players, on Windows 11 (2026-12-30): finished, live, not finalized, cut in the middle
of a fragment, stopped after the first two steps of `finalize`, and the copies by `remux_file`. Three streams of openh264
were used: 1280x720 baseline; a recording whose size changes from 1280x720 to 1024x768 to 320x192, twice; and High profile.
The frame rate was irregular.

| Player | What was checked | Result |
|---|---|---|
| FFmpeg 9.1 | Each decoded frame against the original stream; durations; seeking; colours | Same frames. An error is logged for the incomplete frame of a cut file, but not for its copy |
| Media Foundation (source reader) | Each decoded frame; duration; seeking to a key frame | Same frames. No duration for fragments |
| Chrome 156, `<video>` | Duration, size of the picture, seeking, playback to the end | Correct for all |
| Chrome 156, Media Source Extensions | Live streams and a cut file, added in pieces of 1000 bytes to 64 KiB; seeking | Correct, one buffered range, even with a gap of 1.4 s after `flush_until` |
| GStreamer 1.24 (`qtdemux`) | Number of decoded frames | Correct for all |

- Recordings by three encoders of `xmf-h264`, with three sizes and both entropy codings, were checked in FFmpeg and Chrome
  again: finished and live, with seeking back and forth between the sizes, also with Media Source Extensions.
- A real file of 4.5 GB, and its copy, were opened and seeked near their ends in FFmpeg, Chrome and Media Foundation.
- `Windows.Media.Editing.MediaClip` opens finished and repaired files, but refuses fragments: it needs a duration in the
  header. This is a reason to repair a file before it is edited.
- Files from FFmpeg (plain, fast start, fragmented, hybrid, QuickTime, with audio) were copied with the same frames.
- **Not checked**: Safari, QuickTime and other Apple players, Firefox, VLC, Android, televisions, and Windows 10 or
  Windows Server. `avc3` is the most likely to be refused by some of them; it only appears when the video changes.
