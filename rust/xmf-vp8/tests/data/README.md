# Test streams

Small VP8 streams of the synthetic `testsrc2` source of FFmpeg. Next to each one, the MD5 of the frames that `xmf.dll` with libvpx 1.10.0 gives, one per line.

| Stream | Encoder | Content |
| --- | --- | --- |
| `cadeau.ivf` | `XmfVpxEncoder`, default preset | 176 × 144, 10 frames |
| `altref.ivf` | FFmpeg, libvpx, 2 passes | 131 × 85, 50 packets, 2 of them hidden alt-ref frames |
| `partitions.ivf` | FFmpeg, libvpx, 8 slices | 131 × 85, 12 frames, several token partitions |
| `profile3.ivf` | FFmpeg, libvpx | 131 × 85, 12 frames, bilinear filter and whole pixel chroma vectors |

They were all made for this crate, and have its license.

`crafted.md5` has the MD5 of all frames of each stream that `tests/decoding/craft.rs` makes, by seed. These streams use all the features of the format.

`encoded.md5` has the MD5 of all packets of each sequence that `tests/encoding/sequence.rs` makes, by seed. They come from libvpx 1.10.0, built from its C code with a clock that follows the sequence.
