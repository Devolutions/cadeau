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

## Test without FFmpeg

`tests/data` has a few of these files, and what `ffprobe` found in them, as text. The test compares them with our readers. `known.txt` has
the differences that remain: the test fails when there is a new one, and also when one is gone, so that the list stays right.

To make these files again, after a run in `FOLDER`:

```
cargo run --release -p xmf-container-check -- --save FOLDER
```

## What is not compared

- The duration of packets that are not text: FFmpeg calculates it when the file does not have it.
- The part of the last packet of sound that an MP4 file drops, when it is read: only the edit list tells it. Copies are compared.
- Properties that FFmpeg finds in the frames, such as the colors when the container does not have them.
- Key frames of H.263 and VC-2, which FFmpeg always marks as such.
- The frames of ProRes and WavPack in Matroska when they are read, since FFmpeg adds a header to them. Copies are compared.
