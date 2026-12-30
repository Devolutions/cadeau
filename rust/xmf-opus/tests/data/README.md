# Test streams

Small Opus streams of synthetic sounds, made by libopus 1.6.1 for this crate. They have its license. They have the format of `opus_demo`: for each packet its size and the final state of the entropy coder, both with 4 bytes, then the packet.

| Stream | Content |
| --- | --- |
| `voice.bit` | Mono, SILK then hybrid frames of 10 to 60 ms, with corrections for lost packets |
| `voice-stereo.bit` | Stereo, SILK and hybrid frames, with a part in mono |
| `music.bit` | Stereo, CELT frames of 2.5 to 20 ms, from 16 to 128 kbit/s, with a part in mono |
| `changes.bit` | Changes between SILK, hybrid and CELT every few frames |

Each `.md5` file has the MD5 of the samples that libopus gives, as 16-bit integers, for each sample rate and number of channels. For `losses`, packets 4 and 5 of every 7 are lost. After a lost packet, the decoder gets the next one, to look for a correction in it.

`encoder.md5` has the MD5 of the packets that libopus makes from the samples of these streams, for the settings of `tests/codec/encoder.rs`: for each packet its size with 4 bytes, the lowest first, then its bytes. The library must be the "exact" build of `PORTING.md`.
