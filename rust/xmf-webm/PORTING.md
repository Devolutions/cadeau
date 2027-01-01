# Port of libwebm

This crate replaces the parts of libwebm that libxmf uses: `mkvmuxer` for recordings (`XmfWebM.cpp`), and `mkvparser` for
remuxing (`XmfMuxer.cpp`). It is derived from libwebm, whose notice is in `LICENSE-libwebm`.

It has its own small EBML layer, because the output matches libwebm byte for byte, including the width of each size
field, and because the parser has to tolerate the same damage. The existing crates offer neither.

## API mapping

| Original | Rust |
|---|---|
| `mkvmuxer::Segment` with a seekable writer | `Muxer::new_seekable` |
| `mkvmuxer::Segment` with a writer that cannot seek | `Muxer::new_live` |
| `SegmentInfo`, `AddVideoTrack`, `AddAudioTrack`, `AddTag`, `CuesTrack` | `SegmentHeader`, `Track`, `Tag` |
| `mkvmuxer::Colour`, `Projection` | `Colour`, `Projection` |
| `Segment::AddFrame`, `AddGenericFrame` | `Muxer::write_frame` |
| `Segment::Finalize` | `Muxer::finalize`, which returns the output |
| `XmfWebMMuxer_Remux` | `remux_file`, or `Recording::parse` then `Recording::remux` |
| `Segment::set_reserve_cues_space`, `OutputCues` | `SegmentHeader::cues_room` |
| `-1001`, `-1002`, `-1003` | `RemuxError::Open`, `RemuxError::Parse`, `RemuxError::Mux` |

## Deliberate differences

- A file that ends before its tracks is a parse error: `ParseError::Truncated`, so that a program can wait for the rest of a
  recording that has just started.
- The output is not created when the input is invalid. libxmf created it first.
- `remux_file` refuses to write over its input, whatever the paths: this is detected by locking the input on Windows, and
  by comparing the device and inode elsewhere. libxmf has the same lock on Windows, and erased the file elsewhere. As in
  libxmf, an existing output is replaced directly, not through a temporary file: when the copy fails after it started,
  the previous content is lost and an incomplete file is left.
- The copy of a recording that was interrupted has its real duration, up to its last frame. libwebm writes a duration of 1 until it
  knows the real one, and libxmf copied it: the copy lasted 1 ms, although all its frames were there.
- After a failure of the output, all the calls to a `Muxer` return an error, including `finalize`. libwebm carries on.
- A video frame can come more than 32.767 s after audio that is held for it. The audio then goes before the cluster of
  the video frame, whereas libwebm fails. More than 32.767 s of audio can also come after a video frame.
- The keyframe of a video starts a cluster, where the other videos often have no keyframe. When the indexed video is one of them, the cues leave out
  this cluster, since a player cannot start there. Clusters that start after 30 seconds without a keyframe are in the cues, as in libwebm.
- Audio tracks can be late compared with each other. The held frames are sorted when they could not be written otherwise,
  where libwebm fails.
- Some errors are now `Parse` where libxmf returned `-1003`: an invalid first block, a cluster without a timecode, a tag
  without a name or a text, and a file that ends in the ID of its first cluster. Failures to read a frame are `Parse` too, where libxmf returned `1`.
- Values out of range are errors where libwebm wraps them around and writes a file that cannot be used: dimensions and
  channels over 32 bits, negative or huge timestamps, sampling frequencies over 31 bits, codec delays over 63 bits.
- Sampling frequencies below 1 are errors. libxmf copied them as 0, which its own reader refuses.
- Dimensions from 2^31 to 2^32 are copied, where libxmf made them negative.
- Damage in what is not copied is ignored, where libwebm rejects it: seek head, chapters, cues, and unused settings of a
  track such as the lacing flag.
- HDR metadata with 10,000 cd/m², as FFmpeg writes it, is read, where libwebm refuses the file above 9999.99. A WebM file gets 9999.989,
  so that libwebm can read it, and a Matroska file the exact value. Values that cannot be right are left out, and not the whole file.
- A damaged timecode at the end of a live recording is an error only if it is entirely in the file. libwebm ignores more
  of these cases when the rest of the cluster ends after the file.
- Limits protect from hostile input: 64 MiB for tags, names and codec data, 256 MiB for audio that waits for video.
- libwebm features that libxmf does not use are not ported: chunking and accurate cluster durations.

## Options

The output is the one of libwebm unless one of these is used:

- `SegmentHeader::cues_room` keeps room for the cues before the clusters. libwebm rewrites the file instead, in two passes.
  When the cues are too large, every second one is left out until they fit. They are at the end when none fits.
- `Muxer::set_end` tells when the last frame ends, for the duration.
- `SegmentHeader::has_only_keyframe_cues` leaves out the cues that do not lead to a keyframe.
- `SegmentHeader::has_sorted_blocks` puts held audio after the video frames that are older, where libwebm puts it before. Media
  Source in Chromium 156 refuses files with blocks that are not in order, such as those of FFmpeg with Opus.
- `SegmentHeader::has_detailed_cues` adds the position of the block in its cluster to each cue, and its duration when it is known.
  `Reader` then goes straight to the keyframe, without the rest of the cluster. The duration is not needed for this.
- `SegmentHeader::has_previous_sizes` adds the size of the previous cluster to each cluster (`PrevSize`).
- `SegmentHeader::has_event_list` adds a [list of the events](#list-of-the-events) at the end of the file. The copies of `keep_all`, `cut`, `join`, `split`,
  `shorten`, `convert_to_webm`, `copy_header` and the repair always have one when there are events. Without events, their bytes are the same as before.
- `RemuxOptions::cues_first` calculates the room from the input. A little of it is left empty.
- `RemuxOptions::keep_all` changes the quirks of remuxing that are listed below: all the video, audio and WebVTT tracks are
  copied with their settings, and so are the chapters and the tags, which go to the start of the file. The blocks are in order,
  and the cues index the keyframes of the video. The two details above are written when the input has them. These are still
  lost: other tracks, attachments, and all the lists of chapters but the first one. [`keep_matroska`](#copies-of-matroska-files) keeps
  them. Invalid values are left out. With a
  codec that WebM does not have, the copy is a Matroska file.

In all cases, a block with nothing left to store is skipped, such as an AV1 packet with only a delimiter. Times of 2^63 ns and more are
refused, where libwebm writes a file that nothing can read.

## Other elements of WebM

These are not in libxmf, and are written only when they are not the default value. `Reader`, `keep_all`, `cut`, `join` and `split`
keep them.

- `Track`: `FlagEnabled`, `FlagLacing`, `CodecName`, `MaxBlockAdditionID`, `BlockAdditionMapping`. `VideoSettings`:
  `FlagInterlaced`, `AspectRatioType`, `AlphaMode`.
- `Packet::additions`: data that goes with a frame (`BlockAdditions`), such as its transparency, whose ID is 1. The frame is
  then in a `BlockGroup`, and `ReferenceBlock` tells that it is not a keyframe. The reference is relative, as the format wants. It
  is always the previous frame of the track, although the crate does not know which one the decoder uses.
- `Chapter::string_uid`, `ChapterTitle::countries`, `Tag::level_name` (`TargetType`), `SimpleTag::is_default`, `SimpleTag::binary`.
- Media Source in Chromium 156 refuses a file that has a `BlockAdditionMapping`, but plays it from a URL. It accepts the other ones.
- A cluster can have a wrong `PrevSize`: it is written again, and never used to read. `cut` and `join` only look at the second
  cluster to know if there are some.
- With `keep_all`, `cut`, `join` and `split`, a video whose size is missing is copied with a size of 0, that `Reader` accepts. The
  default remux does the same as libxmf, which refuses its own copy.

The elements for encryption have [their own section](#encryption).

## Reader

`Reader` is new: libxmf had no function to read a file. It gives the frames of the video, audio and text tracks in the
order of the file, and moves to the keyframe before any time. It is based on the parser of the remuxer, with these differences:

- The remuxer copies a file from start to end, and refuses most damage as libwebm does. The reader gives an error for a
  damaged cluster, then goes on with the next one if the size of the damaged one is known. Without a known size, it stops.
- It only reads complete elements. It stops before one that is cut short, and `refresh` lets it go on once the file is longer.
- The cues are only hints. The reader checks that they lead to a keyframe at the right time, and no longer uses one that does
  not lead to a cluster. After 100 of these, it uses none. Without cues, a seek goes through the headers of the clusters and blocks, and the positions of the clusters are
  kept for the next one.
- Laced frames are spaced by the default duration of the track, or by the duration of the block divided by their number.
  Without either, a packet of Opus or Vorbis tells its own duration, unless it is encrypted. `mkvmerge` makes such files, with 8
  packets in each block. Frames of other codecs then all have the time of the block.
- After an error of the input, such as one of a network disk, the same call can be made again: it goes on as if nothing had
  happened. A caller that ignores such errors may thus never end.
- The duration of a packet of Vorbis also depends on the previous one. After a seek, or a block with a single packet, the previous
  one is supposed to be short. The next packets of that block can thus be early by up to 10 ms. They are never late, since they could
  then come after the next block.
- Negative times become 0.
- The duration is unknown when it is the placeholder of a recording that is not finished.
- Frames of other tracks are skipped.

It also reads Matroska files that are not WebM:

- The frames of other video and audio codecs are given as they are. `xmf-ffi` puts start codes in those of H.264.
- `Reader::new_matroska` also gives the WebVTT that `mkvmerge` writes, `S_TEXT/WEBVTT`, as if it was stored like in WebM. Its times inside
  the text become those of the whole file, comments are lost, and the styles are in the private data of the track. It has no purpose, so
  it is given as subtitles. It is skipped when it is encrypted.
- `Reader::new_matroska` also gives the subtitles of SRT files, as `CodecId::Srt`. `Reader::new` and the functions that copy
  files still leave both out: with SRT, the copy could not be a WebM file. The time and the duration are those of the frame, and the data is only the text.
  Other formats of subtitles are skipped.
- `Reader::attachments` lists the files that are inside, and `Reader::read_attachment` reads them in pieces, whatever their size. The
  name comes from the file and can be a path, so nothing here writes them to a folder.

Frames that are compressed as Matroska files allow, or encrypted when the key is absent, give an error, and
`Reader::track_encoding` tells which tracks have them. Only the removal of the same first bytes from each frame ("header
stripping") is undone, and zlib if the caller implements `ZlibDecoder`, since this crate has no dependency. A frame above 256 MiB is
refused then, since a few bytes can give a lot of memory. The older bzlib and lzo are not read. The functions that copy files
refuse compressed ones, except for [complete copies](#copies-of-matroska-files). libxmf copied such frames as they are, without the
element that tells how to read them, so no player could read the copy.

## Encryption

This is not in libxmf. It follows <https://www.webmproject.org/docs/webm-encryption/>: AES-128 in counter mode. This crate has no
cipher: the caller implements `FrameCipher`. The code is in `encryption.rs`.

- `Track::encryption` has the ID of the key. `Muxer` refuses the frames of such a track until `set_cipher` is called, so that
  nothing is written in clear by mistake. All the encrypted tracks of a file have the same key.
- A block has one byte of flags, the 8 bytes of the IV, then the frame. The IVs start at the value that the caller gives, and grow
  by one for each frame of any track, in the order of the file. After the largest one comes 0. Texts skip some, see below.
- Frames are encrypted last. The changes to AV1 packets, the order of the blocks and the cues are the same as without encryption.
- Video, sound and text can be encrypted. Times, sizes, chapters, tags and the title cannot. Additional data, such as the
  transparency of VP8, cannot either, so a frame that has some is refused.
- `Reader::add_cipher` gives a key. Frames that are only partly encrypted, or not at all, can also be read.
- Counter mode does not tell whether a key is right. The start of a VP8, VP9 or AV1 key frame does: if the first one is not valid,
  each frame that has this key gives `ParseError::WrongKey`. In a file without video, a wrong key gives noise.
- A key frame can also be damaged. `Reader` then gives `WrongKey` up to the next good one, and goes on. A copy that needs the key
  looks at 10 key frames before it refuses the file. When none is good, a damaged file and a wrong key look the same.
- Remuxing copies encrypted frames as they are, with their IVs and the ID of the key. `Recording::add_cipher` decrypts them, and
  `Recording::encrypt` encrypts the copy. By default, when all the videos go to one track, they must have the same key.
- `LiveStream` does not read the frames, so it works with encrypted ones.
- Another algorithm or mode, or a key without an ID, is refused, and so are tracks that are compressed and encrypted.

FFmpeg 9.1 looks into the frames before they are decrypted. So does Chromium when it plays a file from `src`, since it reads it with
FFmpeg, but not with Media Source. They drop what does not look right, so the muxer writes the frames in a way that does:

- **Opus.** The flags are taken for the first byte of a packet, of the kind with two frames of the same size. The rest of the block
  must then have an even size, and at most 2550 bytes. The muxer adds a byte to the packets of an odd size before it encrypts
  them: the number of frames, or padding. The sound is the same, and the byte stays when the packet is decrypted.
  - Longer packets are still dropped. This takes 340 kbit/s with packets of 60 ms, and 170 kbit/s with 120 ms.
  - Sound with several streams, which has more than two channels, is not changed. FFmpeg takes the first byte of the IV for a size,
    so it drops all the packets that are too short for it, or none.
- **WebVTT.** FFmpeg looks for the ends of the first two lines, and drops **the rest of the cluster** when it finds none, or a
  carriage return alone. Two line feeds are thus before what is encrypted: the last byte of the IV, and the number of partitions, which
  is 10. All of them are empty but one, which is the whole text. An IV that has a carriage return is not used either. To leave the
  line ends of the cue in clear is not enough: there can be carriage returns in the IV, in the offsets of the partitions and in
  the encrypted bytes before them.
- **Vorbis, VP8, VP9 and AV1.** FFmpeg gives errors, but keeps all the packets.

Files from before this change are read as before. A copy with `Recording::add_cipher` and `Recording::encrypt` repairs them.

## Signatures

This is not in libxmf, nor in WebM. `Muxer::set_signer` signs a file every 10 seconds and at the end, and `check_signatures` checks it. The code is
in `signature/`. This crate has no cryptography: the caller implements `FrameHasher`, `FrameSigner` and `SignatureVerifier`.

The signatures are in the last track, a WebVTT track of metadata with the name `Cadeau signatures`, which is never encrypted. Players ignore
it. Each text is one line, and there is only one way to write it:

```text
version=1 algorithm=ed25519 time=10000000000 end=0 frames=101,500,2 signature=<hexadecimal digits>
```

- `time` is the one of the last frame, in nanoseconds, or the end of the recording when `end` is 1. This one is the last block.
  The block has the time of the last frame, and lasts a millisecond.
- `frames` has the number of frames before it, for each of the other tracks in the order of the header.
- What is signed is `xmf-webm-signature`, a zero byte, the text before ` signature=`, a zero byte, the hash of the header, then the hash
  of each of these tracks. All the hashes are SHA-256.
- The hash of the header is the one of the ID (4 bytes) and the hash of the content of each of these elements, in the order of the file: the tracks, the
  tags, the chapters, and what is in the segment information, except its duration and the names of the programs. Before the first cluster,
  anything else but an index, a void or a CRC is refused.
- The hash of a track starts with the one of the header. Each frame replaces it with the hash of: the previous one, a byte of flags
  (1 for a key frame, 2 when there is a duration, 4 for a padding), the time of the block (8 bytes, signed), the duration (8 bytes), the padding (8
  bytes, signed), the hash of the data, and the ID (8 bytes) and the hash of each addition. Numbers are big-endian. Times are in units of
  the file. The data is the one of the block, thus encrypted if it is.

Notes:

- Another algorithm can come later without another version: its name is signed too. The verifier gets this name, and must refuse
  those that it does not know.
- There is a hash for each track because a repair can change the order of the frames that have the same time.
- `check_signatures` refuses everything that this crate does not write, for instance laced blocks, or a cluster that seems to be in another
  one: a player could show it otherwise. The index is not signed, since a repair writes it again, but it must lead to clusters.
- The [list of the events](#list-of-the-events) is not signed, for the same reason. It is compared with the signed blocks, with the code of
  `check_event_list`: a changed, added or missing event, a second list, or a list elsewhere gives `Changed`. A file without its list is right, since a
  player then reads the whole file. A repair makes the list also when the end is missing, so there can be a list without a last signature.
- Without the end, the file can have more frames after the last signature. If one of them has an earlier time, the file is only proven up
  to this time, since a player would show it there.
- Only the repair keeps the signatures, and the statistics tags of a signed file, which other copies lose. All the other copies leave out
  the track. A copy could be signed again, but by someone else, so this is up to the application.
- `Muxer::add_tag` and `Muxer::add_chapter` fail, and so do detailed cues: these come after the frames.
- A repair works when frames are damaged, but the result is then not right any more, since frames are missing. The part before the
  damage is still proven: `SignatureCheck::proven_ns` tells how much.
- The file is read twice: once for the texts, then for the hashes. Without the end, it is read a third time, for the times.

One bit was changed in each byte of the files of the tests: all of these changes are found, except those that have no effect, such as
the names of the programs.

## Text, chapters and tags

These are not in libxmf, and nothing writes them by default. They follow the WebM container guidelines and RFC 9559.

- `Track::text` makes a WebVTT track, and `Muxer::write_text` writes in it. A text is held until the next video frame, like
  audio. It is in a `BlockGroup`, with its duration when this is known. The duration is at least one timecode unit unless it is 0.
- Subtitles and captions have the track type 0x11, and descriptions and metadata 0x21, like in the files of FFmpeg.
- `SegmentHeader::chapters` and `tags` go before the clusters. `Muxer::add_chapter` and `add_tag` write after them, and the
  seek head tells where this is. A live output has no seek head: `Reader` then does not find them, but `keep_all` does, since it goes
  through the whole file.
- There is one list of chapters in a WebM file. Chapters inside others are put in the same list, and hidden ones are left out, both when
  reading and when writing. [Matroska files](#copies-of-matroska-files) can have more.
- Tags refer to the tracks by their unique ID in a file, and by `TrackNumber` here. A tag about something that is not copied is
  left out, rather than being about the whole file.
- Tags inside tags are left out below 8 levels.
- After a seek, a text that started before the keyframe is not returned, even if it still lasts.

What other programs do with a file that has the four kinds of text, chapters and tags. All of them play it.

| Program | Subtitles and captions | Descriptions and metadata | Chapters | Tags |
|---|---|---|---|---|
| Chromium 156, also with Media Source | No | No | No | No |
| Firefox 161 on Linux | No | No | No | No |
| Media Foundation of Windows 11 | No | No | Not tested | Not tested |
| FFmpeg | Yes | Yes | Yes | Yes |
| MKVToolNix | Listed, but not extracted | Listed by `mkvinfo` only | Yes | Yes |
| GStreamer 1.24 | Yes, as raw data | No | Not tested | Yes |
| libxmf, when remuxing | Dropped | Dropped | Dropped | Dropped after the frames |

A web page can show the text with a `<track>` element and a WebVTT file, or read it from the file itself with `Reader`.

## List of the events

This is not in libxmf, nor in WebM. The events of a recording are between its pictures, so a player on a web page would have to download the
whole file to show them. A finished file has them again in one place after the last cluster, for `Reader::event_list`. The code is in
`event_list.rs`.

The list is the content of a `Void` element, which ends where the index (`Cues`) starts, or at the end of the segment when the index is before
the clusters. It is thus found with the position of the index, from the seek head. The integers with a fixed size are big-endian.

| Bytes | Content |
|---|---|
| 13 | `CADEAU_EVENTS` |
| 1 | Version: 1 |
| 8 | Position of the element in the content of the segment, like in the seek head |
| 1 | Number of the track of the events |
| ... | The events, in the order of their blocks |
| 8 | Size of the whole element, with its ID and its size, which always has 8 bytes |
| 13 | `CADEAU_EVENTS` |

Each event has three integers of variable size (7 bits in each byte, the lowest ones first, and the highest bit set when there are more bytes), then its data:

- The difference with the time of the previous event, or with 0, in units of the file. Its sign is in the lowest bit: 0, -1, 1, -2 are 0, 1, 2, 3.
- The duration of the block in units of the file, plus 1, or 0 when it has none.
- The size of the data, multiplied by 2, plus 1 when it is encrypted and short.
- The data of the block, thus encrypted if it is. When it is encrypted as this crate does, its 41 bytes that are always the same are left out: only the IV
  and the encrypted text are there.

Notes:

- **The text of an event is twice in the file.** A program that removes or changes an event in place, without making another file, must also change
  the list. For instance, it can replace the content of the element with zeros.
- The events are the texts of the only track of metadata, which the headers tell. With several such tracks, or an event that has additional data or
  a padding, there is no list: it could not have everything. When one of the 41 bytes above is not the usual one, all of the data is in the list.
- There is none either in a live stream, or in a file that is not finished.
- In a file with signatures, `check_signatures` compares the list with the events. `Reader` does not, so check such a file before trusting its list.
- The muxer keeps the list in memory until the end, 32 MiB at most. When there is more, the file has no list. A recording with 10 events each second during 8 hours takes about
  6 MB.
- It is made from the blocks that are written, and the functions that copy files never read the one of the original. A removed event is thus not in the copy.
- `Reader` accepts a list when its position, its size and its track are right, and each event can be read. It does not compare it with the blocks:
  `check_event_list` does, and does not need the key. Both find the list with the same function, `event_list::find`.
- With a wrong key, `Reader::next_event` gives an error even before a key frame shows it, unless the noise looks like a cue by chance.
- Why `Void`: `mkvmerge` can copy a tag into the parts that it cuts, with all the events of the recording, and FFmpeg does so with a tag of text. Neither copies a `Void`.
- Why before the index: Chromium downloads what is after the index together with it.

Files with a list play in Chromium 156, also with Media Source, in Media Foundation, FFmpeg and GStreamer 1.24, and MKVToolNix 103 reads them. None of them gives a
warning. Firefox is not tested. `mkvpropedit` keeps the list when it changes the title or the tags.

## Cutting, joining and splitting

`cut`, `join` and `split` are not in libxmf. They copy the frames without decoding them, and write the header, the cues and the
times again.

- A cut starts at the keyframe at or before the time that was asked, and tells which one. Without such a keyframe, it starts
  at the start of the recording.
- When the picture is still for more than 10 seconds before the start, the last keyframe can be hours before. The pictures from
  this keyframe on are then 10 ms apart, or less if there are more than 90, just before the time that was asked, and the still part is
  left out with its sound. With several videos, or more than 450 pictures, the copy starts at the keyframe.
- Opus is exact to a millisecond at both ends. The decoder needs 80 ms of sound to be right: the copy has them, and its codec delay and
  pre-skip are longer by as much, so that they are not played (RFC 7845, 4.2). The last packet has a `DiscardPadding`.
  **What is not played is still in the file: a cut must not be used to hide something.** Other codecs are cut at whole packets.
- Text that is shown at the start stays, for what remains of it. Chapters and the date move too. Tags that count the frames
  or the bytes are removed.
- Recordings can be joined when they have the same video codec, format and colours. The size can change, unless there is a
  display size. Opus can be mono or stereo, and packets of silence fill what is missing: without them, players
  lose the synchronization. Gaps below 5 ms are left, but are added up.
- A recording starts when the picture and the sound of the previous one are finished. If it has nothing for more than a second at its start,
  like a part of a live stream, this time is left out, except in the first recording. The sound that its delay hides is dropped, so
  the first 100 ms of sound are not exactly the original ones.
- All the videos must be transparent, or none, with the same kinds of additional data. Other settings that differ go back to their
  default value.
- Text tracks with the same kind, language and name become one. Tags that the first recording does not have are added.
- A split is a series of cuts. Its sizes are estimated before writing, a little above the real ones.
  Sound that comes before the first keyframe is in the first part, which can thus be longer than asked.
- When the size of the video changes in a recording in VP8, VP9 or AV1, the header of a part has the size of its first picture. It stays as
  it is with a display size or cropping, which would have to change too, and when it was already different at the start of the recording.
- Frames are sorted by time if they are less than a second away from their place, except the pictures of a track, since each can
  need those before it. A time that goes back, which only damaged files have, becomes the one before. This is the same in all the
  copies. A picture that a cut leaves out, because its time is after the end, takes the next ones with it, up to a keyframe.
- Compressed tracks are refused, and damaged parts are left out.
- Matroska files can have pictures that come after later ones that they need, such as the B-frames of H.264. With the codecs that are
  not those of WebM, all the copies keep the order of the file and the times. With VP8, VP9 and AV1, a picture that is late is damage.
  - The other tracks are sorted next to these pictures: a picture takes the place of the earliest one that comes after it. This
    assumes 16 late pictures at most, the limit of H.264 and HEVC. The muxer only compares times within the other tracks, and blocks can
    be earlier than their cluster.
  - A cut can need pictures from after its end. They are in the copy with the "invisible" flag of Matroska, and do not count for the
    duration. FFmpeg ignores this flag. The pictures that are shown before the first keyframe but come after it are left out.
  - After damage, a repair leaves out the pictures that are shown before the next keyframe, since they need what is lost.
  - When a copy is shortened, a change in one of these pictures counts for the group: each was compared with one that is not always
    shown before it.
- Encrypted frames are copied as they are, with their IVs, even when the key is known: each part needs the key of the recording.
  - The first byte of an Opus packet tells how long it lasts, but it is encrypted. The time from one packet to the next is used
    instead, so the ends are only exact when all the packets last the same.
  - Nothing is added to an encrypted track. Where there would be silence, a joined file has a hole, and a recording without sound
    cannot be joined with one that has some.
  - Recordings must have the same key IDs, for the same tracks. Using a key twice with the same IVs is not safe: this is not
    checked, and joining the two recordings does not change it.

## Copies of Matroska files

`Reader::new` only gives what WebM allows, and so do the copies that it makes. `Reader::new_complete`, `RemuxOptions::keep_matroska`,
`Recovery::new_complete` and `FileOptions` keep the rest too. They change nothing for a WebM file, and `Muxer` never writes what is
below in a WebM file, even when the header has it.

- **Tracks.** Subtitles in any codec, buttons and so on, as `TrackSettings::Text` and `TrackSettings::Other`. `S_TEXT/WEBVTT` is not
  converted to the way of WebM.
- **Settings.** For whom a track is, the order of the fields and all the stereo modes have their own names. An element of a track, or of its
  video or audio settings, that this crate does not know is kept as bytes: codec decode settings, links to attachments, operations that
  make a track from others, and so on. IDs inside them stay right, since the copies keep the IDs of the tracks. The unknown
  elements of the colours and of the projection are ignored: they are an error otherwise, as with libxmf.
- **Compressed frames** are copied as they are, with what tells how to read them. `mkvmerge` compresses the subtitles of Blu-ray and
  DVD by default. This is also done with a compression, or an encryption, that this crate does not know. First bytes that were removed
  are put back.
- **Packets without a duration.** Those of Blu-ray subtitles are shown until the next one. A cut starts with the last one before its
  start. This is the case of all the codecs of subtitles and other data that are not WebVTT and SRT. When such a packet only
  changes the previous one, which few files do, the first text of the copy can be wrong until the next complete one.
- **Several packets in a block.** Each gets its own time from the duration of the packets, which is in the track or, for Opus and Vorbis,
  in the data. `RemuxOptions` without `keep_matroska` gives them the time of the block, as libxmf does.
- **Joining.** Two tracks of subtitles become one if they have the same codec, language, name, settings and compression. If not, each
  has its own, since the settings of ASS and VobSub have the styles and the colours.
- **Shortening** needs to read the pictures and the sound, so these cannot be compressed, but the subtitles can.
- **Repairing** a file whose start is damaged can lose the document type. The codecs then tell whether it is Matroska.
- **Duration of sounds.** The packets of AAC, MP3, AC-3, DTS, TrueHD, FLAC, ALAC, WavPack and PCM tell how long they last, or the settings of their
  decoder do: see `sound.rs`, and the crate `xmf-bitstream`. This gives the time of each packet of a block that has no duration, and the end
  of a cut: its last packet then has the sound to drop after this end. Without it, as for the other codecs, a cut has the packets that start
  before its end. Both take the delay of the track into account.
- **Size.** All this is behind the feature `matroska`, on by default. The web player does not have it.

- **Attached files.** `Muxer::write_attachments` writes them after the header and before the first frame, in pieces, so that large ones do not
  take memory. They are at the start of a copy even when they were at the end of the input. One that is cut short is left out.
  - Each part of a split file has all of them, as with `mkvmerge`. If they take more than half of the largest size that is asked, they do
    not count in it: there would be a file for each keyframe otherwise.
  - A joined file has those of all the inputs. When two inputs have the same one, with the same name, type and content, it is there
    once. When two different ones have the same ID, the second one gets a new ID, and the tracks and tags about it follow.
  - They are not signed, so a `Muxer` with a signer refuses them.
- **Chapters.** `SegmentHeader::chapters` is the first list, with its settings in `edition`, and `other_chapters` has the others. Chapters can
  have others inside, up to 8 levels. Hidden and disabled ones are kept.
  - All of them move in a cut, a joined file or a shorter copy. A chapter without an end stops at the next one, or with the one around
    it.
  - Lists that are ordered keep their order. When files are joined, a list only stays ordered if all the files have one at the same
    position: players would leave out the other files.
  - A chapter that plays a part of another file is left out of parts. In a joined file it is only kept in an ordered list, with its times.
- **IDs.** `SegmentHeader::ids` has the ID and name of the file, those of the previous and the next one, and the families. A complete copy
  and a repaired one keep them. The others only keep the families: they are other files, and two files must not have the same ID.
- **Tags** can also be about a list of chapters or an attached file.

Still lost: the elements of a block other than its duration, additions and padding, and what is between the clusters.

## Between Matroska and MP4

`xmf_media::repackage_file` copies a WebM or Matroska file to MP4, or the other way around. It uses the reader and the muxer of this crate, and those
of `xmf-mp4`. Like FFmpeg, it keeps the packets as they are. It differs in this:

- **Times.** Those of Matroska are usually rounded to a millisecond. When all the pictures fit a usual frame rate, the MP4 file has the exact times.
  Those of the sound come from the length of its packets.
- **Sound.** What a decoder drops at the start and at the end is in the edit list of the MP4 file, and in `CodecDelay` and `DiscardPadding` here.
- **What an edit list hides** has the "invisible" flag in Matroska, as in a cut.
- **Events** of a recording are in a track of metadata in both.
- **What is lost** is told: tracks with a codec that the other container does not have, and attached files that are not covers.

## Changes in place

`Changes` replaces the title, the tags and the chapters of a WebM or Matroska file, and adds or removes attached files, without a copy.

- **Places.** Clusters and the index never move. A new element goes where the old one was if it fits, else in another free place, else at the
  end. If the elements before the frames have no room, they are all written again without the free places between them. In a Matroska file,
  the general information can also go after the frames, as with `mkvpropedit`, and the reader looks for it there. WebM files refuse it with
  `ChangeError::NoRoom`, since browsers would not find it: the muxer leaves room for a title of about 50 bytes.
- **Seek head.** It is written again with the new places. Without enough room, it leaves out the first cluster, and then what players find
  before the frames anyway.
- **Changes that stop halfway.** What goes after the old end is written first, and then a journal: a `Void` element at the end of the file
  with the bytes that will be overwritten. Then a mark is set, the rest is written, and the mark is removed. The mark is a zero in place of the
  first byte of the size of the EBML header. Setting it and removing it write one byte, so a change is made as a whole or not at all.
  `Source` reads the saved bytes while the mark is there, so everything that reads files through it finds the recording as it was. The next change
  puts the saved bytes back, once it is sure that it is possible. A journal only counts if all its numbers agree: where it starts, its size,
  and the saved places, which are never in the journal itself. Players do not know the mark, and may refuse such a file until then, or until `Recovery` copies it.
- **Room for the journal.** With `apply_to_file`, the file loses it after the change. With `apply`, it becomes a free place for the next one.
- **Large files.** Attachments of more than 16 MB always go at the end, in pieces, and never in memory.
- **What is removed is erased.** The file becomes shorter if the free place is at its end, only with `apply_to_file`.
- **Damaged files.** A file whose seek head lists an element that is inside another one is refused. The new seek head would not have it.
- **Refused.** Signed files, files that are not finished, and files that have something after the segment and no room before it. Checksums of
  the segment and of the changed elements are removed. The list of the events stays
  where it is, but when it is the last element, a copy of it follows what is added, since readers look for it at the end.

## Tracks alone

`extract_track` saves a track of a WebM or Matroska file as a file that only has this track, without decoding it. It needs the feature `matroska`.

- H.264 and HEVC get start codes, and the parameters of the decoder before each key frame that does not have them. Delimiters stay first.
- AV1 gets its temporal delimiters back. IVF files count time in milliseconds, like the source.
- AAC gets an ADTS header for each packet. This format has no place for the delay of the encoder, so the sound starts with about 20 ms more.
  Only AAC with 1024 samples in a packet is possible.
- Sound without compression becomes WAV, with the lowest byte first. Its size is at most 4 GiB.
- Lines of ASS subtitles are sorted as in the original, for which they all stay in memory, up to 64 MiB.
- Subtitles lose their empty lines, which would end them.

`RawFormat::of` tells which tracks are possible. Opus and Vorbis need an Ogg file, which is not done.

## From Matroska to WebM

`convert_to_webm` copies the tracks that WebM allows. It fails when a video or audio track is not one of them, unless the caller
agrees to leave it out, and always lists the tracks that are lost. The C function only
gives their number. `Reader::is_matroska` tells what the file says that it is, whatever its tracks are.

- An SRT text is almost WebVTT. `&`, `<` and `>` are escaped, except in the tags for bold, italic and underlined text, which are the
  same. `<br>` is a new line. `<font>`, `<s>` and settings such as `{\an8}` are removed. Any other `<...>` is text, as in FFmpeg.
- Empty lines are removed, since they end a text in a WebVTT file. A text with nothing to show is not copied.
- Matroska has its own way to store WebVTT, `S_TEXT/WEBVTT`. It becomes the one of WebM, which has no place for its styles. FFmpeg 9.1
  reads the result, but not the original.
- The file is not checked for the few other elements that WebM does not have: this crate never writes them.

## Checking and repairing

`Recovery` is not in libxmf. It reads the headers of all the blocks, and does not trust the sizes of the clusters.

- After something that makes no sense, it looks for the next cluster. Its first block must make sense too. The block before the damage is
  dropped, unless its cluster ends there, since it can have the wrong length.
- Only the structure is read. Changed bytes inside a frame are only found by a decoder, which the caller gives. With one changed bit, the
  decoders of VP9 and AV1 fail almost always, but the one of VP8 in 6 cases of 100.
- Pictures after a hole wait for a keyframe. The sound does not.
- Pictures that a decoder refuses are copied, since the next ones need them. `repair_without_invalid_pictures` leaves them out, up to
  the next keyframe: the duration of the problem is then what is lost.
- A single wrong time is replaced with the one of the previous frame. When the clock starts again, this is another recording, and the
  copy stops.
- Sound that is missing stays missing: silence is not written. Gaps of less than 500 ms are not problems, as Opus leaves out up to 400 ms
  of silence.
- With the header of another file, only its tracks and its time scale are used. A readable header must describe the same tracks.
  Otherwise the first keyframe must have the codec and the size of the other file. The sound is not checked in this case.
- Tracks that are compressed are not checked, and cannot be repaired. Encrypted frames are copied as they are. Only their number,
  their times and their sizes are checked, and their pictures are not given to the decoder.

`check_checksums` is apart, since only other programs write checksums, such as FFmpeg for Matroska files, and since it reads all the bytes of the elements that have one. It looks at the
children of the segment, where the checksum must come first. The one of the segment itself, and those of smaller elements, are ignored: no
program that we know writes them. We never write a checksum, and changes in place remove those of what they write again.

## Shortening still parts

`shorten` is not in libxmf. The caller tells what changes or can be heard, so there is no decoder here.

- The sound and the texts are read first. Only the pictures of the parts without sound are then decoded, from the keyframe before.
- A pause keeps its start, and the 100 ms before its end. The same time is removed from all the tracks. It starts and ends at packets of the
  first audio track, so that this one has no hole.
- The repeated pictures from the last keyframe of a pause on are needed by the next ones. They are put at equal distances in the pause:
  with others, Media Source in Chromium has a hole before the next keyframe. They are at least 5 ms apart.
- Without sound, Media Source has small holes before some keyframes, as with the original files.

## Copies with other pictures

`CopyWriter` and `copy_header` are not in libxmf. `rewrite_file` of `xmf-media` uses them to encode a part of a recording again.

- The frames of all the tracks are sorted, as with the other copies. A picture is only encoded when the next one is known, which can be
  long after: `hold_from` keeps the other tracks in memory until then. Such a picture comes after the sound of the same time.
- Encrypted recordings are refused, even with the key: new frames need other initialization vectors than the old ones.

## Joining a live stream late

`LiveStream` is not in libxmf. It receives a live stream in pieces of any size, and gives the header and what comes since the last
keyframe.

- The main track is the first video track, or the first audio track if there is no video.
- A start is a copy of the header without what depends on positions (seek head, cues, padding, checksums), a new cluster with the
  timecode of the original one, and the bytes from the keyframe on, as they are. A keyframe only counts once it is complete.
- Only the structure and the flags of the blocks are read, so frames can be encrypted. A `BlockGroup` is a keyframe when it has no
  reference.
- An unknown element after the header is an error, since this is how missing bytes are found. A missing piece that ends between two
  elements is not found.
- The segment and the first cluster of a start have an unknown size, whatever they had.
- Sound starts with the keyframe. Opus is only exact after 80 ms.
- Tested with streams of the recorder and of FFmpeg, in Chromium 156 and FFmpeg. Media Source in Chromium refuses those that FFmpeg
  makes with sound, also from their beginning, since their blocks are not sorted by time.

## VP9

libwebm leaves the codec private data to its caller, and libxmf never wrote any for VP9. It is optional, so nothing changes
by default. `Vp9Config` makes it from the first packet, as the WebM container guidelines describe it. The level is the
lowest one for the size and the frame rate. It does not take the bit rate into account.

The tests compare it with what FFmpeg writes for MP4 files.

## AV1

libwebm copies AV1 packets as they are, and leaves the codec private data to its caller. libxmf never recorded AV1, so
this part is new. It follows the AV1 specification, and "AOM AV1 codec mapping in Matroska/WebM".

- `Av1Config::from_packet` makes the codec private data (`av1C`) and the size from the first packet of the encoder, and
  `Track::av1` makes the track from them. The header can therefore be written only once the first frame is encoded.
- Temporal delimiters, padding and repeated frame headers are removed from the frames.
- A frame is marked as a keyframe only if the caller says so, and if it has a sequence header followed by a key frame
  that is shown. The format forbids the mark otherwise.
- A packet that is damaged is stored unchanged, with the mark that the caller gives.
- Remuxing does the same, so AV1 frames can differ from the ones of the input. As with libwebm, a recording without codec
  private data is an error.

The tests compare the private data with the one that FFmpeg writes, for streams from libaom, SVT-AV1 and rav1e.

## Preserved quirks

- The duration of a recording is the timestamp of its last frame, and ignores how long it is shown. A recording with a
  single frame at zero keeps the placeholder, 1.
- A live stream ends with cues, although nothing points to them.
- The reference of a block with padding is an absolute time, although the format wants a relative one.
- Primaries of 12 (Display P3) are rejected, because the table in libwebm is older.
- When remuxing:
  - the cues index the audio track when there is one, so that some cues point to clusters without a video keyframe;
  - the frames of all tracks of the same type go to the last one;
  - the display size, stereo mode, language and default duration are not copied, and neither are tags after the clusters;
  - the sampling frequency is truncated to an integer;
  - a last cluster of known size is dropped entirely when it is not complete.

## Verification

`XMF_REFERENCE_LIBRARY=<path of xmf.dll> cargo test -p xmf-webm` compares the output with libwebm, byte for byte once the
random track IDs are equal, and the error codes. Without the variable, these tests return early and show as passed. With
it, `sample1-reference.webm` must be next to the library. They cover:

- recordings made on the fly by the native recorder, to a file and to a live buffer;
- `sample1-reference.webm`: muxed again, remuxed, and remuxed when truncated;
- about 50 small files with one particularity each, and two of them truncated at every length;
- one file for each of the main differences above, with the results expected from both implementations.
