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

The decoder gives the same bits as both builds. Only the samples that replace lost packets change with the processor: with AVX2, libopus finds the pitch and filters with other orders, and the last bits are different.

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

### Left out

- What needs neural networks: DRED, the deep concealment of losses, the enhancement of voices (OSCE). They are off by default in libopus.
- The extension for high bitrates (QEXT), custom modes, projections, several streams in a packet, 24-bit samples.
- Extensions in the padding of the packets are ignored.

## Tests

`cargo test` uses the streams of `tests/data`. Their MD5 comes from libopus.

The tests that need the official test vectors or libopus are ignored by default. The vectors are those of <https://opus-codec.org/testvectors/>, for RFC 8251. The library must be the "exact" build, made with `-DBUILD_SHARED_LIBS=ON -DOPUS_X86_MAY_HAVE_SSE2=OFF -DOPUS_X86_MAY_HAVE_SSE4_1=OFF -DOPUS_X86_MAY_HAVE_AVX2=OFF` and a compiler for x86-64 that does not change the order of operations.

```powershell
$env:XMF_OPUS_VECTORS = "folder of the vectors"; $env:XMF_OPUS_REFERENCE = "path of opus.dll"; cargo test --release -p xmf-opus -- --include-ignored
```

They compare each sample, the final state of the entropy coder and the pitch, at the five sample rates, in mono and stereo, with lost packets, corrections, damaged packets and random bytes. The 12 vectors are at most one unit away from the official samples.
