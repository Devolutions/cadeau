"""Writes the large tables of the crate from the text of the AV1 specification.

Usage, with a clone of https://github.com/AOMediaCodec/av1-spec:

    python tools/tables.py path/to/av1-spec src
    cargo fmt

This must not change the files. The specification has other tables, which the crate computes: `--check` compares their
rules with the text of the specification, and writes nothing.
"""

import re
import sys

CONSTANTS = {}


def read_specification(folder):
    """Returns the tables of the specification by name, as lists."""
    chapters = [
        "03.symbols",
        "06.bitstream.syntax",
        "07.bitstream.semantics",
        "08.decoding.process",
        "09.parsing.process",
        "10.additional.tables",
    ]
    texts = [open(f"{folder}/{name}.md", encoding="utf-8").read() for name in chapters]

    for line in texts[0].replace("\\", "").splitlines():
        if match := re.match(r"\| *`?(\w+)`? *\| *([^|]+?) *\|", line):
            try:
                CONSTANTS[match[1]] = eval(match[2].strip("`"), {}, CONSTANTS)
            except (NameError, SyntaxError):
                pass

    for prefix, names in [
        ("BLOCK_", "4X4 4X8 8X4 8X8 8X16 16X8 16X16 16X32 32X16 32X32 32X64 64X32 64X64 64X128 128X64 128X128 4X16 16X4 "
                   "8X32 32X8 16X64 64X16"),
        ("TX_", "4X4 8X8 16X16 32X32 64X64 4X8 8X4 8X16 16X8 16X32 32X16 32X64 64X32 4X16 16X4 8X32 32X8 16X64 64X16"),
    ]:
        CONSTANTS.update({prefix + name: index for index, name in enumerate(names.split())})

    tables = {}
    for text in texts[1:]:
        text = re.sub(r"/\*.*?\*/|<!--.*?-->|//[^\n]*", "", text.replace("\\", ""), flags=re.S)
        for match in re.finditer(r"(?m)^ *([A-Z]\w+) ?((?:\[[^\]]*\] ?)+) ?= ?\{", text):
            end, depth = match.end(), 1
            while depth:
                depth += {"{": 1, "}": -1}.get(text[end], 0)
                end += 1
            body = text[match.end() - 1 : end].replace("{", "[").replace("}", "]")
            body = re.sub(r"\]\s*\[", "],[", body)
            try:
                tables[match[1]] = eval(body, {}, CONSTANTS)
            except (NameError, SyntaxError):
                pass  # Small tables of names, which nothing here needs.
    return tables


def lines(values, indent=4, width=116):
    """Numbers on lines of this width."""
    result, line = [], ""
    for value in values:
        piece = f"{value}, "
        if len(line) + len(piece) - 1 > width - indent:
            result.append(" " * indent + line.rstrip())
            line = ""
        line += piece
    return "\n".join(result + [" " * indent + line.rstrip()])


def replace_tables(path, blocks):
    """Replaces the tables of a file. Each one is found by the start of its line, and ends at the first `];` or `};`."""
    text = open(path, encoding="utf-8").read()
    for start, body in blocks:
        begin = text.index("\n" + start) + 1
        end = min(found for mark in ("\n];", "\n};") if (found := text.find(mark, begin)) >= 0)
        text = text[:begin] + body.rstrip("\n") + text[end + 3 :]
    open(path, "w", encoding="utf-8", newline="\n").write(text)


def write_tables(tables, source):
    def nested(name, values, indent):
        pad = " " * indent
        return "".join(f"{pad}[\n{lines(row, indent + 4)}\n{pad}],\n" for row in values)

    steps = [
        (f"static {name}: ", f"static {name}: [[u16; 256]; 2] = [\n{nested(name, tables[table][:2], 4)}];")
        for name, table in [("DC", "Dc_Qlookup"), ("AC", "Ac_Qlookup")]
    ]
    replace_tables(f"{source}/tables/quantizer.rs", steps)

    def row(taps, width):
        return "[" + ", ".join(f"{tap:{width}}" for tap in taps) + "],"

    filters = tables["Subpel_Filters"]
    assert all(tap % 2 == 0 for kind in filters for taps in kind for tap in taps)
    body = "static INTERPOLATION: [[[i8; 8]; 16]; 6] = [\n"
    for kind in filters:
        body += "    [\n" + "".join(f"        {row([tap // 2 for tap in taps], 3)}\n" for taps in kind) + "    ],\n"
    blocks = [("static INTERPOLATION: ", body + "];")]
    for name, table in [("WARP", "Warped_Filters"), ("UPSCALE", "Upscale_Filter")]:
        rows = "".join(f"    {row(taps, 4)}\n" for taps in tables[table])
        blocks.append((f"pub static {name}: ", f"pub static {name}: [[i16; 8]; {len(tables[table])}] = [\n{rows}];"))
    replace_tables(f"{source}/tables/filters.rs", blocks)

    noise = lines(tables["Gaussian_Sequence"])
    noise = f"pub static GAUSSIAN: [i16; 2048] = [\n{noise}\n];"
    replace_tables(f"{source}/tables/gaussian.rs", [("pub static GAUSSIAN: ", noise)])

    body = "static MATRICES: [[u8; TRIANGLE + 512]; 30] = [\n"
    for level in tables["Quantizer_Matrix"]:
        for weights in level:
            square, wide = weights[MATRIX_32X32:][:1024], weights[MATRIX_32X16:][:512]
            triangle = [square[row * 32 + column] for row in range(32) for column in range(row + 1)]
            body += f"    [\n{lines(triangle + wide, 8)}\n    ],\n"
    replace_tables(f"{source}/tables/matrix.rs", [("static MATRICES: ", body + "];")])

    write_probabilities(tables, f"{source}/entropy/default_cdfs.rs")


# Where the two matrices that the crate keeps start in the ones of the specification.
MATRIX_32X32 = 336
MATRIX_32X16 = 2192


def write_probabilities(tables, path):
    def table(name):
        return tables[f"Default_{name}_Cdf"]

    def rust(values):
        if isinstance(values[0], (list, str)):
            return "[" + ", ".join(value if isinstance(value, str) else rust(value) for value in values) + "]"
        assert values[-2:] == [32768, 0]
        return "c([" + ", ".join(map(str, values[:-2])) + "])"

    def fields(values):
        return "".join(f"    {name}: {rust(value)},\n" for name, value in values)

    # Both components have the same probabilities.
    for name in ("Mv_Class", "Mv_Class0_Fr", "Mv_Fr"):
        assert table(name)[0] == table(name)[1]
    component = fields([
        ("sign", table("Mv_Sign")),
        ("class", table("Mv_Class")[0]),
        ("class0_bit", table("Mv_Class0_Bit")),
        ("class0_fraction", table("Mv_Class0_Fr")[0]),
        ("class0_high_precision", table("Mv_Class0_Hp")),
        ("bits", table("Mv_Bit")),
        ("fraction", table("Mv_Fr")[0]),
        ("high_precision", table("Mv_Hp")),
    ])

    colours = [[table(f"Palette_Size_{size}_{plane}_Color") for size in range(2, 9)] for plane in ("Y", "Uv")]
    names = {
        "intra_frame_y_mode": "Intra_Frame_Y_Mode",
        "y_mode": "Y_Mode",
        "uv_mode": ["Uv_Mode_Cfl_Not_Allowed", "Uv_Mode_Cfl_Allowed"],
        "angle_delta": "Angle_Delta",
        "use_intra_block_copy": "Intrabc",
        "partition_8": "Partition_W8",
        "partition": ["Partition_W16", "Partition_W32", "Partition_W64"],
        "partition_128": "Partition_W128",
        "segment_id": "Segment_Id",
        "is_segment_id_predicted": "Segment_Id_Predicted",
        "tx_depth": ["Tx_8x8", "Tx_16x16", "Tx_32x32", "Tx_64x64"],
        "splits_tx": "Txfm_Split",
        "filter_intra_mode": "Filter_Intra_Mode",
        "use_filter_intra": "Filter_Intra",
        "interp_filter": "Interp_Filter",
        "motion_mode": "Motion_Mode",
        "new_mv": "New_Mv",
        "zero_mv": "Zero_Mv",
        "ref_mv": "Ref_Mv",
        "drl_mode": "Drl_Mode",
        "compound_mode": "Compound_Mode",
        "is_inter": "Is_Inter",
        "is_compound": "Comp_Mode",
        "skip_mode": "Skip_Mode",
        "skip": "Skip",
        "comp_ref": "Comp_Ref",
        "comp_bwd_ref": "Comp_Bwd_Ref",
        "single_ref": "Single_Ref",
        "mv": None,
        "has_palette_y": "Palette_Y_Mode",
        "has_palette_uv": "Palette_Uv_Mode",
        "palette_size": ["Palette_Y_Size", "Palette_Uv_Size"],
        "palette_colour": colours,
        "delta_q": "Delta_Q",
        "delta_lf": "Delta_Lf",
        "delta_lf_multi": ["Delta_Lf"] * 4,
        "intra_tx_set1": "Intra_Tx_Type_Set1",
        "intra_tx_set2": "Intra_Tx_Type_Set2",
        "inter_tx_set1": "Inter_Tx_Type_Set1",
        "inter_tx_set2": "Inter_Tx_Type_Set2",
        "inter_tx_set3": "Inter_Tx_Type_Set3",
        "use_obmc": "Use_Obmc",
        "inter_intra": "Inter_Intra",
        "inter_intra_mode": "Inter_Intra_Mode",
        "wedge_index": "Wedge_Index",
        "wedge_inter_intra": "Wedge_Inter_Intra",
        "comp_group_idx": "Comp_Group_Idx",
        "compound_idx": "Compound_Idx",
        "compound_type": "Compound_Type",
        "comp_ref_type": "Comp_Ref_Type",
        "uni_comp_ref": "Uni_Comp_Ref",
        "cfl_sign": "Cfl_Sign",
        "cfl_alpha": "Cfl_Alpha",
        "use_wiener": "Use_Wiener",
        "use_self_guided": "Use_Sgrproj",
        "restoration_type": "Restoration_Type",
    }

    def values(name):
        if name is None:
            return ["MV", "MV"]
        if isinstance(name, str):
            return table(name)
        return name if name is colours else [table(name) for name in name]

    modes = fields([(field, values(name)) for field, name in names.items()])
    coefficients = ""
    for index in range(4):
        points = [table(f"Eob_Pt_{count}")[index] for count in (16, 32, 64, 128, 256)]
        # These do not depend on the class of the transform.
        points += [[[cdf, cdf] for cdf in table(f"Eob_Pt_{count}")[index]] for count in (512, 1024)]
        coefficients += "CoefCdfs {\n" + fields([
            ("all_zero", table("Txb_Skip")[index]),
            ("eob_point", points),
            ("eob_extra", table("Eob_Extra")[index]),
            ("dc_sign", table("Dc_Sign")[index]),
            ("base_eob", table("Coeff_Base_Eob")[index]),
            ("base", table("Coeff_Base")[index]),
            ("range", table("Coeff_Br")[index]),
        ]) + "},\n"
    replace_tables(path, [
        ("const MV_COMPONENT: ", f"const MV_COMPONENT: MvComponentCdfs = MvComponentCdfs {{\n{component}\n}};"),
        ("const MV: ", "const MV: MvCdfs = MvCdfs {\n    joint: " + rust(table("Mv_Joint"))
            + ",\n    components: [MV_COMPONENT, MV_COMPONENT],\n};"),
        ("pub(super) static MODES: ", f"pub(super) static MODES: ModeCdfs = ModeCdfs {{\n{modes}\n}};"),
        ("pub(super) static COEFS: ", f"pub(super) static COEFS: [CoefCdfs; 4] = [\n{coefficients}\n];"),
    ])


def check_rules(tables):
    """Compares what the crate computes with the tables of the specification."""
    sides = [("Tx_Width_Log2", "Tx_Height_Log2"), ("Mi_Width_Log2", "Mi_Height_Log2")]
    transforms, blocks = [list(zip(tables[width], tables[height])) for width, height in sides]

    # `tables/scan.rs`
    for width_log2, height_log2 in transforms:
        width, height = 1 << width_log2, 1 << height_log2
        name = f"_Scan_{width}x{height}"
        if (scan := tables.get("Default" + name)) is not None:
            expected = []
            for line in range(width + height - 1):
                diagonal = [(row, line - row) for row in range(line + 1) if row < height and line - row < width]
                goes_up = width > height or (width == height and line % 2 == 0)
                expected += reversed(diagonal) if goes_up else diagonal
            assert scan == [row * width + column for row, column in expected], name
        if (scan := tables.get("Mrow" + name)) is not None:
            assert scan == list(range(width * height)), name
        if (scan := tables.get("Mcol" + name)) is not None:
            assert scan == [row * width + column for column in range(width) for row in range(height)], name

    # `tables/matrix.rs`
    sizes = [(2, 2), (3, 3), (4, 4), (5, 5), (2, 3), (3, 2), (3, 4), (4, 3), (4, 5), (5, 4), (2, 4), (4, 2), (3, 5),
             (5, 3)]
    for weights in (weights for level in tables["Quantizer_Matrix"] for weights in level):
        square, wide = weights[MATRIX_32X32:][:1024], weights[MATRIX_32X16:][:512]
        start = 0
        for size in sizes:
            for row in range(1 << size[1]):
                for column in range(1 << size[0]):
                    (long, long_log2), (short, short_log2) = sorted(
                        [(column, size[0]), (row, size[1])], key=lambda side: side[1], reverse=True)
                    short_side = 5 if size[0] == size[1] else 4
                    long, short = [
                        (position << step) + ((1 << step) + 1) // 2 - 1
                        for position, step in ((long, 5 - long_log2), (short, short_side - short_log2))
                    ]
                    source = square if size[0] == size[1] else wide
                    assert weights[start] == source[short * 32 + long], (size, row, column)
                    start += 1
        assert start == len(weights)

    # `types.rs`
    for index, (width, height) in enumerate(blocks):
        assert tables["Size_Group"][index] == min(3, width, height)
        halved = (max(0, width - 1), max(0, height - 1))
        assert blocks[tables["Subsampled_Size"][index][1][1]] == halved
    for index, value in enumerate(tables["Div_Lut"]):
        assert value == ((1 << 22) + (256 + index) // 2) // (256 + index)


if __name__ == "__main__":
    folder, target = sys.argv[1:]
    specification = read_specification(folder)
    if target == "--check":
        check_rules(specification)
    else:
        write_tables(specification, target)
