# Test streams

H.264 streams with start codes, from the folder `res` of openh264 v2.7.0. They were made by Cisco, and have the license in `LICENSE-openh264`.

| Stream | Content |
| --- | --- |
| `test_vd_1d.264` | 320 × 192, 9 frames, baseline profile: CAVLC, I and P slices |
| `test_vd_rc.264` | 320 × 192, 9 frames, baseline profile: CAVLC, I and P slices |
| `Cisco_Men_whisper_640x320_CABAC_Bframe_9.264` | 640 × 320, 9 frames, main profile: CABAC, I and B slices, spatial direct prediction |
| `Cisco_Men_whisper_640x320_CAVLC_Bframe_9.264` | 640 × 320, 9 frames, main profile: CAVLC, I and B slices, spatial direct prediction |

The MD5 of their frames is in `tests/decoding/media.rs`. It is the one that openh264 gives.
