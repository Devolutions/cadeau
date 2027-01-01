# Tests with random input

This program tests the readers and the decoders of XMF with damaged files, so that any file only gives a picture, a sound or an
error. It is not part of the library.

It starts from the test files of the other crates and from files that it makes. It changes them at random, and then checks more than
the absence of a panic:

- overflow checks and debug assertions are on;
- an input takes less than 60 seconds, no allocation is larger than 256 MB, and all the inputs in progress use less than 1 GB;
- a decoder gives the same pictures with one thread and with several ones, and none above its size limit;
- after damaged packets, a decoder that receives a valid stream gives the right pictures;
- a copy that the library makes of a damaged file is valid;
- a picture that can be read is the same after it is written and read again;
- the result does not depend on how a live stream is cut into pieces, or on where the reader was before;
- a file without its damaged pictures has none left;
- a file whose writing fails still has what was flushed before;
- a file with pictures that are encoded again has no original packet of them.

| Target                                  | What it tests                                                                     |
| --------------------------------------- | --------------------------------------------------------------------------------- |
| `vp8`, `vp9`, `av1`, `h264`             | Sequences of packets, with changes of size, flushes, and 1 to 4 threads           |
| `h264-low-delay`                        | The same packets without delay: the same pictures, but in decoding order          |
| `h264-formats`                          | Packets with any chroma format and up to 14 bits, without loss too                |
| `h264-encoder`                          | Drawings with any settings: the packets, what the decoder shows, and its error    |
| `h264-desktop`                          | The same for remote desktops, with right and wrong hints, and late decoders       |
| `desktop-encoder`                       | The same with 4:2:0 and 4:4:4 colors, pauses of them, lost packets, own pictures  |
| `desktop-joiner`                        | Drawing areas from any packets and pictures, with any size                        |
| `colors`                                | Converting parts of pictures of any size, compared with one pixel at a time       |
| `opus`, `vorbis`                        | Sequences of packets, with losses, corrections and resets                         |
| `sound-headers`                         | What the packets of the sounds of other programs tell, such as AAC and FLAC       |
| `png`, `bmp`, `webp`, `jpeg`, `avif`    | Reading a picture, then writing it in all the formats                             |
| `webm-reader`                           | Reading, seeking and choosing tracks, in a file that can grow                     |
| `webm-copy`, `webm-edit`, `webm-repair` | Copying, cutting, joining, splitting, shortening, checking and repairing          |
| `webm-in-place`                         | Changing titles, tags, chapters and attached files without a copy                 |
| `webm-live`                             | Joining a live stream                                                             |
| `webm-encryption`                       | Reading and copying encrypted frames, with, without and with another key           |
| `webm-signature`                        | Signed recordings: what is proven must be exactly what was signed                 |
| `webm-matroska`                         | Reading other Matroska files: attachments, compressed frames, conversion to WebM  |
| `mp4`                                   | Reading, seeking and copying                                                      |
| `mp4-file`                              | Reading any MP4 file, with all its tracks                                         |
| `mp4-copy`                              | Copying any MP4 file in the three layouts: the packets must be the same           |
| `mp4-edit`                              | Cutting, joining and splitting any MP4 file                                       |
| `mp4-builder`                           | Making MP4 files from packets with any times, settings and codecs                 |
| `mp4-encrypted`                         | Reading, encrypting, decrypting and copying encrypted MP4 files                   |
| `mp4-segments`                          | Dividing any MP4 file into the small files of HLS and DASH, and reading them      |
| `mp4-metadata`                          | Reading and replacing the tags, the covers and the chapters of MP4 files          |
| `matroska-extract`                      | Saving the tracks of any WebM or Matroska file alone                              |
| `mp4-writer`                            | Writing frames, sound and events in any order, to a file that can fail            |
| `media-preview`                         | Pictures of a file at several times and sizes, for all the codecs                 |
| `media-pictures`                        | Leaving out the damaged pictures of a file, or its still parts                    |
| `media-sound`                           | Sound packets of a file, with wrong times too                                     |
| `media-rewrite`                         | Encoding some groups of pictures again, and copying the others                    |
| `media-redact`                          | Hiding an area, which must be black in the whole copy                             |
| `media-convert`                         | Encoding a file with another codec                                                |
| `media-still`                           | Finding where nothing happens, compared with a player that decodes everything     |
| `media-repackage`                       | Copying Matroska files to MP4 and back                                            |
| `media-readers`                         | Readers and writers that give a few bytes at once, or that fail                   |

## Usage

From the folder `rust`:

```sh
cargo run --profile checked -p xmf-robustness -- --seconds 60 --seed 1
```

Everything depends only on the seed and on the number of the input. When something is wrong, the program shows both, and ends with
code 1:

```text
FAILED: av1 input 1234: it panics
  Again: xmf-robustness --seed 1 --number 1234 av1
```

`--save FILE` also writes the input to a file, and `--file FILE` tests a file. Another version of the test files or of this program
makes other inputs, so keep the file until the problem is fixed. The tests of the crate that has the problem should then get a small
input that shows it.

`cargo test` only runs a few inputs, to check this program itself.

## New targets

A target is a function that accepts any bytes and panics when a result is wrong: see `src/targets`. It needs valid inputs, in
`src/seeds.rs`. The other files of a crate must be small, and must not come from a real recording.
