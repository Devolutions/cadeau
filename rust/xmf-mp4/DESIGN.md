# MP4 files of XMF

This crate writes MP4 files with a video track, an Opus track if there is sound, and events and tags. It also repairs the
ones that were interrupted. It has no `unsafe` code, and only depends on `xmf-bitstream`, which reads the headers of the codecs.
Its API follows `xmf-webm`.

## Files

While recording to a seekable output, or for ever on an output that cannot seek:

```
ftyp
free            16 bytes, only in a seekable output
moov            tags, and description of the tracks, without any sample
moof mdat       a fragment: a few consecutive frames, their sound and their events, with their own index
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

## Video

| Codec | Sample entry | Samples |
|---|---|---|
| H.264 | `avc1` or `avc3`, with `avcC` | NAL units with their lengths |
| AV1 | `av01`, with `av1C` | The packets, without temporal delimiters, padding and repeated frame headers |
| VP9 | `vp09`, with `vpcC` | The packets |
| VP8 | `vp08`, with `vpcC` | The packets |

- The settings come from the first key frame. All the codecs repeat them in each key frame, so when they change, nothing else is
  needed: a finished file keeps a single sample entry, with the first settings. A live stream gets a new `moov`, as for H.264.
- `vpcC` needs a level. It comes from the size, for 60 frames per second: a recorder does not know its frame rate, and a level that is
  too high does no harm.
- `vpcC` has colours too. They are the ones of the track, or else those that the key frame tells, which are only the matrix
  and the range. `Recording::colour` reads them when there is no `colr` box, since other programs often only write `vpcC`.
- VP8 has no profile or colours. FFmpeg writes `vp08` in the same way. Chrome plays it from a file, but not with Media Source
  Extensions: WebM is better for VP8.
- `Frames` gives the packets as they are in the file. Key frames of AV1 without a sequence header get the one of the sample
  entry, which other programs may leave out of the samples.

## Sound

The sound is a second track, whose times are in samples at 48 kHz.

- The sample entry is `Opus`, with the header of the stream in a `dOps` box.
- Each packet lasts until the next one. When its time is less than 1 ms away from the end of the previous one, it follows it,
  since times that were rounded to milliseconds would change all the durations. Otherwise, the previous one becomes longer
  or shorter. A sample has 12 hours at most, so packets of silence are added in longer pauses.
- The last packet can be shorter than its content (`Frame::discard_padding_ns`): players stop there.
- The decoder adds a delay, 6.5 ms with our encoder. An edit list skips it in the final index. Fragments have no edit
  list, because players disagree about it, so that a player that does not know the delay plays the sound 6.5 ms later.
  `Frames` gives the same times for both, which are the ones that the muxer had, and that WebM has.
- The sound cannot start before the first frame. It can start later, with a gap in the edit list, but Media Foundation
  ignores it: silence at the start is better.
- `sgpd` and `sbgp` say that a player must decode 80 ms before the position of a seek.
- Without a new frame, the sound still goes on. The fragments then only have sound, and the last frame waits, since its
  end is not known.
- A file whose header has a sound track, but where no packet came, has no such track in its final index.

## Events

An event has a time, a kind and a text, such as `window` and the title of a window. They are in a text track, `tx3g`.

- The first line of each text is the kind. The kind and the text have 65,534 bytes at most together, which is a limit of `tx3g`.
  `wvtt` has none, and has a field for the kind, but FFmpeg cannot read it.
- The track is named `Events`, and it is not enabled, so that players do not show it as subtitles. This name is also how
  `Recording` knows it.
- An event lasts until the next one, and the last one until the end of the video. In fragments, an event is written without
  waiting for the next one, so its duration there is one unit.
- Two samples cannot have the same time. The second event is then moved by 1/90000 of a second.
- After 12 hours without an event, there is a sample without a text, which `Frames` does not return.
- A file whose header has this track, but where no event came, has no such track in its final index.

## Tags

They are names and values, at the end of `moov`. They are written first, so that an interrupted recording has them.

- `udta` has `TITLE` and `COMMENT`, in the form of iTunes: Windows only reads this one.
- `meta`, with `keys` and `ilst`, has the others, with any name. No tag is in both forms, because FFmpeg would then show its
  value twice.
- When a file has both forms, `Recording::tags` returns the first one, and what only the other one has. Other names of the older
  form, and values that are not texts, are not read or copied.

## Files of other programs

`Recording` only accepts what `Muxer` can write. The module `file` reads the files of all programs, also those of QuickTime, with all
their tracks. It gives the packets as they are in the file, for any codec. Both read files with the same code, in `src/parse`. The
differences are the `Rules`: a recording has no empty sample, and no frame that is shown in another order than it is decoded.

- **Times.** A packet has the time at which it is decoded, and the one at which it is shown. Both have the edit list: what is
  before the start is negative, such as the delay of AAC. Only the first part of the edit list that plays something counts, like in
  most players, and the caller can see the others. Offsets that are negative move the time of decoding, so that it is never after the other one.
- **Sound without compression** has a sample for each instant, 48000 per second for example. It is grouped into packets of 1024 samples
  at most, that are in a single chunk. The size of a sample then comes from its format, because the tables of QuickTime files have a
  wrong one.
- **Order.** Packets come in the order of the file as long as the tracks are less than one second apart. Reading is then sequential
  for most files.
- **Seeking** goes to a key frame of the video that is shown before the time. The other tracks go to what is played with it.
- **Roles.** `Track::roles` tells whether subtitles are forced, and whether a track is a commentary or for people who hear or see badly. It
  comes from the `kind` boxes, with the names of DASH, like in the files of FFmpeg.
- **Damage.** A track that cannot be read does not prevent reading the others, and `Reader::damage` tells the first problem. The
  number of packets is limited by the size of the file: a small file could otherwise tell that hundreds of tracks have the same data.
- **Memory.** It is about the one of the tables in the file. A file of 1 GB with 1.7 million packets opens in 0.4 seconds.

`Movie` copies such a file without changing the packets, with its index first or last, or in fragments. Everything is known before
the copy starts, so the output does not need to seek.

- **What is kept.** The fields that `Track` and `MovieInfo` have are written again. All the other boxes are copied as they are, except those with
  positions in the file: tags, covers, `udta`, `meta`, and what is not known. References to tracks that the copy does not have are removed.
- **What is lost.** `subs`, `stdp` and `cslg` in the sample tables, and boxes besides `moov`. A copy in fragments has no `sidx` and no `mfra`.
- **Order.** It is the one in which the `Reader` gives the packets. A chunk ends when the track changes, or after a second.
- **Groups of samples** (`sgpd` and `sbgp`) follow their samples. They tell for example how much sound to decode after a seek.
- **Edit lists** get their real durations, since those of a file with fragments are zero. When the first packet does not start at zero, the
  edit list tells it, with a time scale that is exact for all the tracks. In fragments, the packets start later instead, because
  many players do not support a time without packets there.
- **Fragments** start with a key frame of the first video. What an edit list hides before the start is then at negative times, which some players
  play anyway, such as FFmpeg and Chrome with a whole file. They do not for a plain file.
- **Limits.** Tracks whose data is in another file are refused before anything is written. So is a copy that is 4 times larger than
  the input, which tracks that share their data could give.

## Cut, join and split

`Movie::cut`, `append` and `split` change what a copy has. The packets stay the same.

- **Cut.** The start is a key frame of the video, at or before the time that is asked, or this exact time. The frames before an exact
  start are needed to decode the next ones, so the copy has them, and the edit list hides them. FFmpeg and
  Chromium follow it. Media Foundation does not, and plays everything.
- **Sound** also starts a little before, because decoders need the previous packets: one for AAC, 80 ms for Opus. The edit list hides them.
  This is as short as possible, since Media Foundation plays it, which makes the sound late. For an exact start, all the sound from the
  key frame on is there: the pictures and the sound then stay together in such players.
- **Frames that are shown before the first key frame**, but come after it, need those before the cut. They are left out, and the key frame
  keeps its time.
- **Time scale.** The edit lists use the one of the whole file, which is often milliseconds. It becomes the smallest one that is exact for all the tracks,
  up to 10 million.
- **Join.** Tracks of the same kind follow each other, first those that have the same language. The others are added, with nothing before.
  Each file starts where the previous one ends, that is where its longest track does: the edit list has a part for each file.
  When a file has nothing for more than a second at its start, as a part of a live stream does, this time is left out, like in WebM.
- **What can follow.** The codec and the settings of the sound must be the same. The settings of the video can change, with another sample
  entry. A decoder must support this, and FFmpeg does not show the right shape.
- **Files that were split** give the same frames again when they are joined. A frame that is at the end of a part and at the start of the next one,
  because other frames need it, is only there once.
- **Split.** The parts start at key frames, or every 100 ms without a video. Their size is known before they are written, because
  the index comes first and its size can be computed. The largest part under the limit is found with a binary search.
- **Chapters** of both kinds, and the date, move with the content. The tags and covers go to each part, and a joined file has those of the first one.
- **Limits.** An application that reads such a file with `Recording` sees what the edit list hides.

`remux_file` reads a file in both ways. It uses `Recording` for what `Muxer` wrote, and `Movie` for the other files, or when a `Recording`
would lose packets or show what an edit list hides.

## Files made from packets

`MovieBuilder` makes a `Movie` from packets that do not come from an MP4 file, for example from Matroska. It can then be cut, joined
and written like the others.

- **Codecs.** The configuration is the one of `SampleEntry::decoder_config`, which is also the private data of Matroska. Those of VP8, VP9, AC-3,
  E-AC-3 and TrueHD come from the first packet, and from each key frame for VP8 and VP9, since the size can change. ProRes, DNxHD, pictures without compression,
  TTML and old sound codecs are refused.
- **Data.** A packet is copied in memory, or is a part of the input. A whole Matroska file is then converted without having its data in memory.
- **Times.** The caller gives the time at which a packet is shown, in the order of decoding. The times of decoding are the same ones, sorted,
  and early enough for the frames that come after a later one. The edit list hides this delay, and what is before zero.
- **Rounded times** can be replaced once all packets are known, with `change_times`. `xmf-media` finds the exact frame rate of a Matroska
  file in this way.
- **Texts** can overlap. `tx3g` and `wvtt` have one packet at a time, so a text that lasts longer than another one is in several packets.
  `CueDecoder` does the opposite.

## Tags, covers and chapters

- **Tags** are read in four forms: the list of iTunes, the one with any names that QuickTime and `Muxer` write, and the texts of older
  QuickTime files and of phones. The names are the ones that FFmpeg and Matroska use, such as `TITLE`. Each name is there once.
- **Replacing them** writes the list of iTunes, which most programs read, and removes the other forms. Names that iTunes does not have are
  in its `----` items. What is not a tag stays.
- **Chapters** are in a list, `chpl`, or in a track of texts. The track is preferred, because the list has 255 chapters at most, and titles of 255 bytes.
  Both are written. Apple programs need the track, in the form of QuickTime also in an MP4 file, as FFmpeg does. When the first chapter does not start at
  zero, the track has an empty title before it, which FFmpeg shows as a chapter.

## Encryption

`file/protection/` has the encryption of ISO/IEC 23001-7, and no cipher: the caller implements `BlockCipher`, as `xmf-aes` does.

- **Reading.** The four schemes, `cenc`, `cens`, `cbc1` and `cbcs`, with the settings of the track, of a group of samples or of a fragment, and in
  `senc`, or `saiz` and `saio`. A track can have several keys. `Reader::add_key` gives them by their IDs. A packet whose key is missing, or whose
  settings are damaged, is returned as it is in the file, with `Packet::is_encrypted`. The older format of Smooth Streaming (PIFF), in `uuid` boxes, is not
  supported.
- **Copies** do not need a key: they have the same packets and the same settings, also after a cut, and after a join of files with different keys.
- **`Movie::encrypt`** writes `cenc` or `cbcs`, and **`Movie::decrypt`** neither. Old keys are only needed for what changes. The packets are read,
  decrypted and encrypted one at a time.
- **What is encrypted.** Pictures, sound and texts. The track of the chapters, time codes, tags and covers stay readable, and so do all the sizes and
  times.
- **Pictures** keep their headers readable, since players read them. This is so for H.264, HEVC, VVC, AV1, VP8 and VP9: the first 32 bytes of each slice,
  tile or frame stay clear, and so do the units that are not slices. Only whole blocks of 16 bytes are encrypted, so a slice of less than 48 bytes
  stays clear: it only tells that nothing changes there. A packet of another codec is encrypted as a whole, and so is one that is not valid.
- **The pattern of `cbcs`** is one block out of ten for pictures with known parts. Sound and other packets have none: programs
  do not agree on what a pattern means for a whole packet.
- **Numbers.** In `cenc`, each packet has the next number of 64 bits from a first one, over all the tracks. With a random first number, two files with the
  same key do not share one.
- **Key ID.** A `pssh` box for any system has the IDs of all the keys, so that a page learns them from the `encrypted` event. Chromium only plays encrypted
  files through Media Source, which needs fragments.
- **Sound without compression** has one sample for each moment in the file, and the encryption would need settings for each of them. The copy has
  packets of several of them instead.

## Segments

`file/segments.rs` writes a movie as the small files of HLS and DASH, and `file/manifest.rs` the lists that players load first. Nothing here opens a
file: the caller gives a function that creates an output from a name.

- **One format for both.** Each track has an `init` file with its `moov`, and segments with a `styp` and a fragment, as CMAF defines it. `fragments.rs`
  divides the packets, in the same way as for `Layout::Fragments`. A segment has one sample entry, so it also ends where the codec settings change.
- **Edit lists stay.** CMAF also allows to move the times of the pictures instead, but FFmpeg then shows the video later than the sound.
- **Texts** become one WebVTT file, since few players read them in MP4 files. FFmpeg refuses a DASH manifest with such a file, unless it gets
  `-allowed_extensions ALL`.
- **Encrypted movies** have no playlist: `EXT-X-KEY` needs the address of the key, which only the application knows. Their texts are left out, because a
  WebVTT file would be readable.
- **Several videos**, such as two screens, are variants in HLS, which has no better way, and separate sets in DASH.
- **Names of codecs** such as `avc1.64001f` come from `SampleEntry::media_type_codec`.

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
  `flush_until` with the current time. In a live stream with sound or events, this would leave a gap when the next frame comes
  later. The recorder then calls `flush_finished`, which keeps the last frame, and writes this frame again a little later.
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
  and a way to unpack samples for `Frames`.
- **The key frames of a finished file are not read when it is opened.** They are only needed for fragments, whose sample
  entry does not know the parameter sets that came later.

## Limits

- Memory: the current fragment, and the index of a seekable output, which is 4 bytes per frame, 8 more when the duration
  changes, 4 more for a key frame, and 24 per fragment. 10 hours at 30 frames per second make an index of 4.5 MB.
- 2^26 frames and packets of sound in a file (7 days at 60 frames per second), 1 GiB in a frame, 31 sequence and 255 picture parameter sets.
- `Muxer` and `Recording` have no reordered frames (B frames) or encryption, and no other sound than Opus: make a file first, then copy it with a key. The date is only in `mvhd`, not in the tracks. The tags have 8 MiB at most.
- `Recording` also reads plain and fragmented files from other writers, with these limits: the first video track, the first sound track
  if it is in Opus, the events and the tags, but not the subtitles. Edit lists only count for the time between the tracks.
- Sound that comes before the first frame is copied, but `Frames` does not return it, since it has no time.
- After an error of the input, `Frames::next_frame` tries the same frame again. After a damaged frame, it goes to the next one.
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
- Sound was checked with files of 12 seconds that have a click and a white picture at each second (2026-12-31): finished, not
  finalized, live and repaired, with 25 frames per second and with one frame every 5 seconds. In FFmpeg, the clicks are
  exactly at their times when the file has its index, and 6.5 ms later in fragments. Media Foundation gives the same, except that
  it ignores the gap before a sound that starts late. Chrome plays and seeks in all of them, also with Media Source
  Extensions.
- The same files with events and tags too (2026-12-31): FFmpeg exports each event at its time, and reads each tag once. Explorer
  shows the title and the comment, also of a live stream. Chrome and Media Foundation play and seek as before, and show no
  subtitles, also with Media Source Extensions, where the page names only the two codecs.
- AV1, VP9 and VP8 (2026-12-31): files of 640x360, and with changes to 320x240 and back, finished, live and repaired. FFmpeg decodes
  the same pictures as from the streams, also after a seek. Chromium plays them to the end, seeks, and sees each change
  of size, also with Media Source Extensions, except for VP8. **Not checked** in Media Foundation.
- Files from FFmpeg (plain, fast start, fragmented, hybrid, QuickTime, with audio) were copied with the same frames.
- **Not checked**: Safari, QuickTime and other Apple players, Firefox, VLC, Android, televisions, and Windows 10 or
  Windows Server. `avc3` is the most likely to be refused by some of them; it only appears when the video changes.
