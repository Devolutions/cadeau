# Test streams

Small VP9 streams of the synthetic `testsrc` and `testsrc2` sources of FFmpeg. Next to each one, the MD5 of its frames as decoded by libvpx 1.10.0, in the format of the libvpx test vectors.

| Stream | Encoder | Content |
| --- | --- | --- |
| `cadeau.ivf` | `XmfVpxEncoder`, default preset, 1 thread | 176 × 144, 10 frames |
| `cadeau-tiles.ivf` | `XmfVpxEncoder`, default preset, 4 threads | 1088 × 130, 6 frames, several tile columns |
| `adaptive.ivf` | FFmpeg, libvpx | 98 × 66, 12 frames, probabilities adapted after each frame |
| `altref.ivf` | FFmpeg, libvpx, 2 passes | 128 × 96, 24 frames, superframes with a hidden frame, blocks predicted from two frames |
| `intra-only.ivf` | FFmpeg, libvpx, then edited | 128 × 96, 9 frames, starts with an intra-only frame, another one in the middle, both hidden then shown by other packets |
| `scaled.ivf` | FFmpeg, libvpx, then edited | 9 frames, 128 × 96 then 96 × 80 then 128 × 96 without a key frame, references of another size |
| `i440.ivf`, `i444.ivf` | FFmpeg, libvpx | 66 × 50, 4 frames, profile 1 |
| `i420-12bit.ivf` | FFmpeg, libvpx | 66 × 50, 4 frames, profile 2 |
| `i422-10bit.ivf` | FFmpeg, libvpx | 66 × 50, 4 frames, profile 3 |

They were all made for this crate, and have its license. No frame of the libvpx test vectors is used.

The two edited streams come from error resilient streams of the same source, whose frames can be decoded in another context. Only bits of the frame headers were changed, since the encoder options of FFmpeg cannot give these frames:

- `intra-only.ivf`: two key frames got the header of a hidden intra-only frame. The second one only replaces reference 1. Three packets that show an existing frame were added.
- `scaled.ivf`: frames 3 to 5 come from a 96 × 80 encoding, and the others from a 128 × 96 one. Frames 3 and 6 got an explicit size instead of the size of their first reference.
