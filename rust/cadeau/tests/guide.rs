//! The C and C# code of `docs/guide.md` must be in the programs of `docs/examples`, which are compiled.
//!
//! The Rust code of the guide is in the documentation tests of this crate.

#![allow(unused_crate_dependencies)]

/// Returns the blocks of code of a language.
fn blocks<'a>(guide: &'a str, language: &str) -> Vec<&'a str> {
    let start = format!("```{language}\n");
    guide
        .split(&start)
        .skip(1)
        .map(|rest| rest.split("```").next().unwrap_or(rest))
        .collect()
}

/// Removes the indentation, since the guide has less of it, and the line ends of Windows.
fn unindent(text: &str) -> String {
    text.lines().flat_map(|line| [line.trim_start(), "\n"]).collect()
}

fn check(language: &str, program: &str) {
    let guide = unindent(include_str!("../../../docs/guide.md"));
    let program = unindent(program);
    let blocks = blocks(&guide, language);
    assert!(blocks.len() >= 5, "there is an example for each part");
    for block in blocks {
        assert!(
            program.contains(block),
            "this code is not in the {language} program:\n{block}"
        );
    }
}

#[test]
fn the_c_code_is_in_the_program() {
    check("c", include_str!("../../../docs/examples/guide.c"));
}

#[test]
fn the_csharp_code_is_in_the_program() {
    check("csharp", include_str!("../../../docs/examples/Guide.cs"));
}
