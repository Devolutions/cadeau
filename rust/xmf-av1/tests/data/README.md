# Test streams

Small AV1 streams of the synthetic `testsrc2` and `mandelbrot` sources of FFmpeg, encoded with `aomenc` of libaom 3.15.3. Next to each one, the MD5 of its frames as decoded by dav1d, in the format of the libaom test vectors.

| Stream | Content |
| --- | --- |
| `screen.ivf` | 128 × 96, 12 frames, real time, palettes and intra block copies |
| `compound.ivf` | 130 × 98, 24 frames, slowest speed, hidden frames, blocks predicted from two frames |
| `tiles.ivf` | 300 × 140, 5 frames, several tiles in several groups |
| `scaled.ivf` | 200 × 100, 10 frames, super-resolution, frame sizes that change without a key frame |
| `resilient.ivf` | 66 × 50, 4 frames, error resilient, no order hints |
| `lossless.ivf` | 66 × 50, 2 frames, lossless |
| `monochrome.ivf` | 66 × 50, 4 frames, no chroma, quantizers and filters that change with the blocks |
| `i420-10bit-grain.ivf` | 130 × 98, 8 frames, film grain, quantizer matrices |
| `i444.ivf` | 128 × 96, 4 frames, profile 1, palettes |
| `i444-10bit.ivf` | 66 × 50, 4 frames, profile 1, segments |

They were all made for this crate, and have its license. No frame of the libaom test vectors is used.
