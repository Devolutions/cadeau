// Builds the WebAssembly packages into `pkg`.
//
//   node web/build.mjs [simd] [scalar] [--module NAME[,NAME...]]... [--without CODEC[,CODEC...]] [--measure]
//
// Without `--module`, this is the package `pkg/simd`, which records and plays WebM. A module has only some functions, so that a page
// does not download the others: `--module play` makes `pkg/simd-play`, and `--module edit,sign` makes `pkg/simd-edit-sign`, with both.
// `--module all` makes a package for each of them. The names are the features of `Cargo.toml`.
//
// `--without av1,vorbis` leaves out codecs that a page does not need: `av1`, `h264`, `opus` or `vorbis`. The package is then `pkg/simd-play-no-av1-no-vorbis`.
// A recording with such a codec gives an error when it is decoded.
//
// `simd` (the default) uses 128-bit vectors, which all browsers have since 2023, and `scalar` does not. `--measure` adds what
// the checks and the measurements of the page need, and keeps the names of the functions, which a stack shows. The variables
// RUST_TOOLCHAIN and WASM_BINDGEN select other programs.

import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { gzipSync } from "node:zlib";

const crate = dirname(dirname(fileURLToPath(import.meta.url)));
const workspace = dirname(crate);
const MODULES = ["image", "images", "webm", "play", "edit", "mp4", "convert", "encode", "record", "sign", "write", "desktop"];
/** Those with codecs that they can be built without. VP8 and VP9 are always there. */
const WITH_CODECS = ["play", "convert", "encode", "record"];
const CODECS = ["av1", "h264", "opus", "vorbis"];
const { values, positionals: variants } = parseArgs({
  allowPositionals: true,
  options: { measure: { type: "boolean" }, module: { type: "string", multiple: true }, without: { type: "string" } },
});
const { measure } = values;
const without = values.without?.split(",") ?? [];
for (const name of without) {
  if (!CODECS.includes(name)) {
    throw new Error(`unknown codec ${name}`);
  }
}
/** Rust 1.100.0 and 1.100.1 make wrong code for some loops with vectors. Check a newer version before you use it: see the README. */
const TOOLCHAIN = "1.94.1";
const target = "wasm32-unknown-unknown";
// Without a name, it has the default features.
const modules = (values.module ?? [""]).flatMap((name) => (name === "all" ? MODULES : name)).map((name) => name.split(",").filter(Boolean));
for (const name of modules.flat()) {
  if (!MODULES.includes(name)) {
    throw new Error(`unknown module ${name}`);
  }
}

const builds = (variants.length ? variants : ["simd"]).flatMap((variant) => modules.map((features) => ({ variant, features })));
for (const { variant, features } of builds) {
  if (!["simd", "scalar"].includes(variant)) {
    throw new Error(`unknown variant ${variant}`);
  }
  // Another directory for each variant, so that building one does not build the other again.
  const targetDir = join(process.env.CARGO_TARGET_DIR ?? join(workspace, "target"), `wasm-${variant}`);
  const cargoArgs = ["build", "--release", "--locked", "--target", target, "-p", "cadeau-wasm"];
  if (features.length) {
    cargoArgs.push("--no-default-features");
  }
  if (measure || features.length) {
    const codecs = features.some((name) => WITH_CODECS.includes(name)) ? CODECS.filter((name) => !without.includes(name)) : [];
    // All of them have a feature together, for the measurements.
    const all = codecs.length === CODECS.length ? ["codecs"] : codecs;
    cargoArgs.push("--features", [...features, ...all, ...(measure ? ["measure"] : [])].join(","));
  }
  execFileSync("rustup", ["run", process.env.RUST_TOOLCHAIN ?? TOOLCHAIN, "cargo", ...cargoArgs], {
    cwd: workspace,
    stdio: "inherit",
    env: {
      ...process.env,
      CARGO_TARGET_DIR: targetDir,
      // The signatures and the encryption come from crates that also ask the system for random numbers, which are only a way to fail here:
      // what needs some gets them from the page.
      RUSTFLAGS: `${variant === "simd" ? "-C target-feature=+simd128 " : ""}--cfg getrandom_backend="unsupported"`,
    },
  });
  const out = join(crate, "pkg", [variant, ...features, ...without.map((name) => `no-${name}`)].join("-"));
  execFileSync(
    process.env.WASM_BINDGEN ?? "wasm-bindgen",
    ["--target", "web", "--out-dir", out, join(targetDir, target, "release", "cadeau_wasm.wasm")].concat(measure ? [] : "--remove-name-section"),
    { stdio: "inherit" },
  );
  const module = readFileSync(join(out, "cadeau_wasm_bg.wasm"));
  console.log(`${module.length} bytes, ${gzipSync(module, { level: 9 }).length} with gzip, in ${out}`);
}
