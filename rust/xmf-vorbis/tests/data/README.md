# Test streams

Small Ogg Vorbis streams of synthetic sounds, made by FFmpeg for this crate:

| Stream | Content | Encoder |
| --- | --- | --- |
| `mono.ogg` | A voice-like tone with noise, 16 kHz | libvorbis |
| `stereo.ogg` | Notes that fade and noise, 44.1 kHz, with short and long blocks | libvorbis |
| `surround.ogg` | A tone in each of 6 channels, 48 kHz | libvorbis |
| `other-encoder.ogg` | Notes that fade, 32 kHz | The one of FFmpeg |

`samples.md5` has the MD5 of the samples that libvorbis gives for all the packets, as 16-bit integers with the lowest byte first. The test `checksums_are_those_of_libvorbis` compares them with the library.
