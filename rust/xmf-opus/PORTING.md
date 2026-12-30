# Porting notes

This crate is a port of libopus 1.6.1 (commit `22244de5a79bd1d6d623c32e72bf1954b56235be`), in its floating-point version. SILK uses integers, as in libopus.

## Same results as libopus

The last bits of a sum of floating-point numbers depend on the order of the additions, and thus on the vector code of each processor. This crate has only one order, on all platforms: the one of the SSE code of libopus, with four lanes. The other choices are:

- No multiplication and addition with a single rounding.
- `src/math.rs` has its own logarithm, exponential and trigonometric functions, because those of the system are not the same everywhere.
- The tables of windows and rotations are computed, then rounded to the 8 digits that the tables of libopus have.

Two builds of libopus 1.6.1 are used for the comparisons:

| Build | Options | Use |
| --- | --- | --- |
| "exact" | No SSE2, SSE4.1 nor AVX2: only the SSE code that all x86-64 processors have | The bits must be the same |
| "AVX2" | The default ones | Quality and speed |

A normal libopus is the "AVX2" build. Its encoder does not write the same packets as the "exact" one, so do not expect them from this crate.

The encoder writes the same packets as the "exact" build, for all the settings below. The decoder gives the same bits as both builds. Only the samples that replace lost packets change with the processor: with AVX2, libopus finds the pitch and filters with other orders, and the last bits are different.

## Decoder

| C | Rust |
| --- | --- |
| `opus_decoder_create` | `Decoder::new`. It cannot fail. |
| `opus_decode_float`, `opus_decode` | `Decoder::decode`, with `f32` or `i16` |
| the same without a packet | `Decoder::decode_lost` |
| the same with `decode_fec` | `Decoder::decode_correction` |
| `OPUS_RESET_STATE` | `Decoder::reset` |
| `OPUS_SET_GAIN` | `Decoder::set_gain` |
| `OPUS_SET_PHASE_INVERSION_DISABLED` | `Decoder::set_phase_inversion_disabled` |
| `OPUS_GET_FINAL_RANGE`, `OPUS_GET_BANDWIDTH`, `OPUS_GET_PITCH` | `Decoder::final_range`, `bandwidth`, `pitch` |
| `opus_packet_get_nb_samples` | `packet_len`, at 48 kHz. It also checks the layout of the packet. |

An error leaves the decoder usable. As in libopus, few damaged packets give an error: most of them give samples.

### Differences

- `decode` needs room for the packet only. In libopus, the length of the output of a lost packet is a parameter. Here it is the length of `out`.
- Samples of a packet with several frames are not lost when `out` is too short: nothing is decoded.

## Encoder

| C | Rust |
| --- | --- |
| `opus_encoder_create` | `Encoder::new`. It cannot fail. |
| `opus_encode_float`, `opus_encode` | `Encoder::encode`, with `f32` or `i16`. The duration comes from the number of samples. |
| `OPUS_APPLICATION_VOIP`, `AUDIO`, `RESTRICTED_LOWDELAY` | `Application::Voice`, `Audio`, `LowDelay` |
| `OPUS_SET_BITRATE` | `EncoderSettings::bitrate` |
| `OPUS_SET_VBR`, `OPUS_SET_VBR_CONSTRAINT` | `rate_control` |
| `OPUS_SET_COMPLEXITY` | `complexity` |
| `OPUS_SET_SIGNAL` | `signal` |
| `OPUS_SET_FORCE_CHANNELS` | `channels` |
| `OPUS_SET_BANDWIDTH`, `OPUS_SET_MAX_BANDWIDTH` | `bandwidth`, `max_bandwidth` |
| `OPUS_SET_DTX` | `dtx` |
| `OPUS_SET_INBAND_FEC`, `OPUS_SET_PACKET_LOSS_PERC` | `error_correction`, `loss_percent` |
| `OPUS_SET_LSB_DEPTH` | `depth` |
| `OPUS_SET_PREDICTION_DISABLED` | `independent` |
| `OPUS_SET_PHASE_INVERSION_DISABLED` | `no_phase_inversion` |
| `OPUS_GET_LOOKAHEAD`, `OPUS_GET_FINAL_RANGE` | `Encoder::lookahead`, `final_range` |

`Encoder::set_settings` changes all the settings at once. A value that is out of range becomes the nearest valid one, where libopus gives an error. There is no reset: make a new encoder.

| File of libopus | Module |
| --- | --- |
| `src/opus_encoder.c` | `encoder` |
| `src/analysis.c`, `src/mlp.c`, `src/mlp_data.c` | `analysis` |
| `src/repacketizer.c` | `packet` |
| `celt/celt_encoder.c` | `celt::encoder`, `celt::decisions` |
| `silk/enc_API.c`, `silk/float` | `silk::encoder` |

## In a file

`StreamHeader` is the header that WebM and MP4 need, from RFC 7845. In WebM:

- the private data of the codec is `StreamHeader::to_bytes`, its delay is `codec_delay_ns`, and the pre-roll of seeks is `SEEK_PRE_ROLL_NS`;
- the first packet has the timestamp 0. Players remove the delay of the codec, so that the first sample of the input is at 0 too;
- at the end, the encoder needs `lookahead` more samples of silence, and enough to fill the packet. The discard padding of the last packet is what was added to fill it.

`tests/codec/webm.rs` does this. Chrome 159 plays such files, with VP8 or VP9, with the sound at the time of the picture. Its `decodeAudioData` starts 0.5 ms too late, as it does for the files of FFmpeg.

## Speed

Time of this crate, with 1.00 for the "AVX2" build of libopus, on one thread. Both programs run one after the other. "After" is the average of 3 separate runs, which differ by up to 0.05. The crate only uses the instructions that all x86-64 processors have, and libopus also uses AVX2.

| Encoder: sound, bitrate, complexity | Before | After |
| --- | --- | --- |
| Stereo, 128 kbit/s, 10 | 1.31 | 0.91 |
| Stereo, 96 kbit/s, 9 | 1.30 | 0.90 |
| Stereo, 64 kbit/s, 9 | 1.25 | 0.86 |
| Stereo, 64 kbit/s, 5 | 1.33 | 0.87 |
| Stereo, 96 kbit/s, 0 | 1.43 | 0.93 |
| Stereo, 32 kbit/s, 9 | 1.23 | 0.94 |
| Mono, 32 kbit/s, 9 | 1.27 | 0.94 |
| Voice, 32 kbit/s, 9 | 1.25 | 0.92 |
| Voice, 16 kbit/s, 9 | 1.27 | 0.93 |
| Voice, 16 kbit/s, 5 | 0.92 | 0.80 |
| Voice, 16 kbit/s, 1 | 1.12 | 1.00 |

| Decoder | Before | After |
| --- | --- | --- |
| The 12 test vectors, average | 1.01 | 0.86 |
| The slowest one | 1.08 | 0.96 |

What made it faster, without a change of the output:

- `celt::vq`: the search of the pulses estimates all the places with vectors, and compares only the closest ones exactly. libopus trusts the estimates, so that its packets depend on the processor.
- `silk::encoder::quantizer`: the states of the 4 paths are in the lanes of vectors.
- Long sums where each addition waits for the one before run side by side: 4 subframes, 4 delays or 4 signals at once. The order of the additions in each sum stays that of libopus.
- No branches on signs or on noise, which the processor cannot foresee.

## Left out

- What needs neural networks: DRED, the deep concealment of losses, the enhancement of voices (OSCE). They are off by default in libopus.
- The extension for high bitrates (QEXT), custom modes, projections, several streams in a packet, 24-bit samples.
- The encoders with only SILK or only CELT (`OPUS_APPLICATION_RESTRICTED_SILK`, `RESTRICTED_CELT`), and the choices for surround sound.
- Extensions in the padding of the packets are ignored.

## Tests

`cargo test` uses the streams of `tests/data`. The MD5 of their samples, and of the packets that the encoder makes from these samples, come from libopus.

The tests that need the official test vectors or libopus are ignored by default. The vectors are those of <https://opus-codec.org/testvectors/>, for RFC 8251. The library must be the "exact" build, made with `-DBUILD_SHARED_LIBS=ON -DOPUS_X86_MAY_HAVE_SSE2=OFF -DOPUS_X86_MAY_HAVE_SSE4_1=OFF -DOPUS_X86_MAY_HAVE_AVX2=OFF` and a compiler for x86-64 that does not change the order of operations.

```powershell
$env:XMF_OPUS_VECTORS = "folder of the vectors"; $env:XMF_OPUS_REFERENCE = "path of opus.dll"; cargo test --release -p xmf-opus -- --include-ignored
```

For the encoder, they compare 220,000 packets of synthetic sounds, with settings that change at random during each stream, and also with samples that are too loud or not numbers. For the decoder, they compare each sample, the final state of the entropy coder and the pitch, at the five sample rates, in mono and stereo, with lost packets, corrections, damaged packets and random bytes. The 12 vectors are at most one unit away from the official samples.
