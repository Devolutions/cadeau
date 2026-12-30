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

# Checking the tables again

`tools/tables.py` writes the large tables from the text of the specification, and leaves the rest of the files as it is. It only needs Python and a clone of <https://github.com/AOMediaCodec/av1-spec>. The files here come from the commit `5e04f3f75e73a5898d7616c47c52f032144b8f80`.

    python tools/tables.py path/to/av1-spec src
    cargo fmt -p xmf-av1

After this, `git diff` must show nothing. With `--check` instead of `src`, the script compares the rules that the crate uses for the other tables (scans, matrices, block sizes) with the ones of the specification.

# Choices

- `forbid(unsafe_code)`. Vectors come from the crate `wide`.
- Main profile: 8 and 10 bits, 4:2:0 or luma only. Not 12 bits, nor 4:2:2, nor large scale tiles.
- Functions on samples are generic: bytes for 8 bits, and 16-bit words for 10 bits.
- Coefficients are stored one column after the other. The first pass of a transform works on rows, so a vector then has the same column of 8 rows, without swapping them first. The order of the scans takes this into account.
- With 8-bit samples, all the values between the steps of the transforms have 16 bits, so they use vectors of 16 bits. With 10 bits, they use vectors of 32 bits.
- The encoder looks at the whole picture before it codes anything: which squares of 8x8 changed, and which motions of whole parts of the screen explain it (`changes.rs`, `moves.rs`). Hashes of squares chosen by their content find scrolled text at any distance.
- Predictions to blend (`Half`) are 16 times the samples. With 10 bits, an offset keeps them in 16 bits.
