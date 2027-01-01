# Test streams

H.264 streams with start codes, from the folder `res` of openh264 v2.7.0. They were made by Cisco, and have the license in `LICENSE-openh264`.

| Stream | Content |
| --- | --- |
| `test_vd_1d.264` | 320 × 192, 9 frames, baseline profile: CAVLC, I and P slices |
| `test_vd_rc.264` | 320 × 192, 9 frames, baseline profile: CAVLC, I and P slices |
| `Cisco_Men_whisper_640x320_CABAC_Bframe_9.264` | 640 × 320, 9 frames, main profile: CABAC, I and B slices, spatial direct prediction |
| `Cisco_Men_whisper_640x320_CAVLC_Bframe_9.264` | 640 × 320, 9 frames, main profile: CAVLC, I and B slices, spatial direct prediction |

The MD5 of their frames is in `tests/decoding/media.rs`. It is the one that openh264 gives.

These two were made for this crate. Each has several short streams, one after the other. Most of them are random streams of `src/decoder/random`, and the last ones are lossless videos of the test pattern of FFmpeg, encoded with x264.

| Stream | Content |
| --- | --- |
| `formats.264` | 8 bits per sample, 68 frames: 4:0:0, 4:2:2 and 4:4:4, then lossless 4:2:0, 4:2:2 and 4:4:4 |
| `deep_formats.264` | 9 to 14 bits per sample, 88 frames: 4:0:0, 4:2:0, 4:2:2 and 4:4:4, then lossless 4:2:2 and 4:4:4 |
