# xmf-container-check

Compares `xmf-webm` and `xmf-mp4` with FFmpeg. This crate is only for tests, and is not published.

It makes about 350 small files with FFmpeg: Matroska, WebM, MP4, fragmented MP4 and QuickTime, with each codec and each structure
that FFmpeg can write. All the pictures and sounds are generated. For each file:

1. `read`: our reader must give the same tracks, packets, times, key frames, languages, chapters, tags and attachments as `ffprobe`.
2. `copy` and `remux`: a copy made by our writer, or by our function for this, must be the same for `ffprobe`, and FFmpeg must decode the same
   pictures and sound from it.
3. `cut` and `join`: `ffprobe` must find the packets that are expected, and FFmpeg must decode them without an error.

```
cargo run --release -p xmf-container-check -- FOLDER [FILTER]
```

This writes a table of the differences. The most usual ones in real files are first: each file has a weight from 1 to 5, and the score is the
sum of the weights. `FILTER` keeps only the files whose names contain it. All the differences are in `FOLDER/details.tsv`. The files stay in
the folder, and are used again the next time. `ffmpeg` and `ffprobe` 9.1 must be in the `PATH`.

```
cargo run --release -p xmf-container-check -- --show ffprobe FILE
cargo run --release -p xmf-container-check -- --show webm FILE
```

These show what a file has, as text. The same command with two readers and a `diff` tells what is different.

## Files that we write

```
cargo run --release -p xmf-container-check -- --write FOLDER [FILTER]
```

This takes the recordings of `FOLDER`, and about 20 files that FFmpeg makes, and runs each way to write a file on them: both muxers, for files and
for live streams, `remux`, the converter to each codec in WebM and in MP4, the redactor, and for WebM and Matroska `cut`, `join`, `split` and
`repair`. There are about 2,000 new files, in `FOLDER/out`. For each of them:

- `ffprobe` and `ffmpeg` must read it without a warning.
- Our readers must find the same tracks, packets, times and durations as `ffprobe`.
- Our decoders and those of FFmpeg must give exactly the same pictures, at the same times, and nearly the same sound.
- It must have what the source has: pictures, sound, events, tags and chapters, except what the function is made to change, and what
  `Converter::losses` tells. New pictures must look like the old ones.
- Moving to some times must give the last key frame before, in our readers and in FFmpeg.

Some recordings are encrypted, signed, or both. FFmpeg cannot decrypt WebM, so it only compares the structure and the times. OpenSSL, which must
be in the `PATH`, decrypts some frames and compares them. Nothing may be read without the key. The signatures must be right in the
files that keep them, and must not be when a byte that matters is changed. Files are also encrypted, decrypted, and given another key. The keys are in the source, and
protect nothing.

The recordings come from the recorder, which is in the native library. With the feature `recorder`, the program makes them first, and compares them with what the
recorder received. It needs the library to link:

```
cargo rustc --release -p xmf-ffi --crate-type cdylib
cp target/release/xmf_ffi.dll.lib xmf.lib
cargo rustc --release -p xmf-container-check --bin xmf-container-check --features recorder -- -L native=.
```

The DLL must then be next to the program, or in the `PATH`.

## Long files

```
cargo run --release -p xmf-container-check -- --long FOLDER [FILTER]
cargo run --release -p xmf-container-check -- --hours FOLDER [FILTER]
```

`--long` makes files of an hour that are larger than 4 GB, and files of 60 days, in WebM and in MP4: their positions, sizes and times do not fit in 32 bits. They
repeat a few pictures, so this is quick, but needs 30 GB of free space. They are then copied, cut, split, joined and repaired. Only the first files stay in the folder.

`--hours` does the same as `--write` with recordings of an hour. With the feature `recorder`, it makes them first. This takes much longer.

## Test without FFmpeg

`tests/data` has a few of these files, and what `ffprobe` found in them, as text. The test compares them with our readers. `known.txt` has
the differences that remain: the test fails when there is a new one, and also when one is gone, so that the list stays right.

`tests/data/recordings` has a small recording for each codec, with sound, events, tags and another size in the middle. A second test writes files from
them in the same ways, and reads them with our readers and decoders only. Its `known.txt` is used in the same way.

To make these files again, after a run in `FOLDER`:

```
cargo run --release -p xmf-container-check -- --save FOLDER
```

The small recordings are those of `--write`, and must be in `FOLDER` too.

## What is not compared

- The duration of packets that are not text: FFmpeg calculates it when the file does not have it.
- The part of the last packet of sound that an MP4 file drops, when it is read: only the edit list tells it. Copies are compared.
- Properties that FFmpeg finds in the frames, such as the colors when the container does not have them.
- Key frames of H.263 and VC-2, which FFmpeg always marks as such.
- The frames of ProRes and WavPack in Matroska when they are read, since FFmpeg adds a header to them. Copies are compared.
- What a player shows for an encrypted file: FFmpeg cannot decrypt WebM.
- The exact samples of Opus: FFmpeg uses `libopus` here, since its own decoder gives others.
