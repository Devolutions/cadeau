# Where the code comes from

The source is the text of the AV1 specification, version 1.0.0 with Errata 1. Comments name its sections or its variables where that helps. The structure, the types and the code are our own.

| Part | Specification | Notes |
| --- | --- | --- |
| `bits.rs`, `header` | 4.10, 5.5, 5.9, 7.20 | |
| `entropy` | 8.2, 8.3 | The specification only describes the decoder. The encoder is the inverse, checked by reading back what it writes. |
| `entropy/default_cdfs.rs` | 9.4 | Generated from the text of the specification. The values are stored as 32768 minus the ones of the specification. |
| `tables/quantizer.rs`, `filters.rs`, `gaussian.rs` | 7.12.2, 7.11.3, 7.16, 7.18.3 | Generated. The interpolation filters are divided by 2: they are all even. |
| `tables/matrix.rs` | 9.5 | Generated. Only the matrices of 32x32 and 32x16 are stored: the others are samples of these. |
| `tables/scan.rs` | 9.2 | Computed. The orders are simple. |
| `transform` | 7.13 | The steps have the order of the specification, on vectors of 8 rows or columns. |
| `predict` | 7.11 | |
| `transform/forward.rs` | 7.13 | The specification only describes the inverse. The steps are those of the inverse, run backwards. |
| `encoder` | | Our own methods. The specification only says how to read a stream. |
| `block` | 5.11, 7.9, 7.10, 8.3.2 | The same functions read and write the blocks. |
| `recon` | 7.11, 7.12.3 | From the blocks to the samples, for the decoder and the encoder. |
| `filter` | 7.14 to 7.18 | They change the frame in place. CDEF and the restoration first keep the rows around their bands. |
| `obu.rs`, `decoder` | 5.3, 5.9 to 5.11, 7.4, 7.18, 7.20, 7.21 | |

# Checking the tables again

`tools/tables.py` writes the large tables from the text of the specification, and leaves the rest of the files as it is. It only needs Python and a clone of <https://github.com/AOMediaCodec/av1-spec>. The files here come from the commit `5e04f3f75e73a5898d7616c47c52f032144b8f80`.

    python tools/tables.py path/to/av1-spec src
    cargo fmt -p xmf-av1

After this, `git diff` must show nothing. With `--check` instead of `src`, the script compares the rules that the crate uses for the other tables (scans, matrices, block sizes) with the ones of the specification.

# Choices

- `forbid(unsafe_code)`. Vectors come from the crate `wide`.
- 8 and 10 bits, 4:2:0, 4:4:4 or luma only. Not 12 bits, nor 4:2:2, nor large scale tiles.
- A packet gives at most one frame: the last one that it shows. With layers, this is the largest one.
- Functions on samples are generic: bytes for 8 bits, and 16-bit words for 10 bits.
- Coefficients are stored one column after the other. The first pass of a transform works on rows, so a vector then has the same column of 8 rows, without swapping them first. The order of the scans takes this into account.
- With 8-bit samples, all the values between the steps of the transforms have 16 bits, so they use vectors of 16 bits. With 10 bits, they use vectors of 32 bits.
- The encoder looks at the whole picture before it codes anything: which squares of 8x8 changed, and which motions of whole parts of the screen explain it (`changes.rs`, `moves.rs`). Hashes of squares chosen by their content find scrolled text at any distance.
- Then it looks once at each changed square of 8x8 (`analysis.rs`): its colours, its edges, and what stays after the likely predictions. This gives the quantizer of the frame (`rate.rs`), and the sizes and the kinds of the blocks (`tile.rs`). Modes are only tried for the blocks that are coded. The costs come from measurements on recorded screens and films.
- Areas that were coded with a bad quality are coded again when nothing else needs the bits.
- Predictions to blend (`Half`) are 16 times the samples. With 10 bits, an offset keeps them in 16 bits.

# Tests of the decoder

`tests/data` has small streams with the MD5 of their frames from dav1d. The libaom test vectors are not in the repository, see `tests/decoding/main.rs`. During the development, the decoder also gave the same frames as dav1d for about 200 streams of libaom, SVT-AV1 and rav1e, which used all the tools that the options of these encoders can turn on.
