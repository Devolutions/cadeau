// Builds the WebAssembly packages into `pkg`.
//
//   node web/build.mjs [simd] [scalar] [--measure]
//
// `simd` (the default) uses 128-bit vectors, which all browsers have since 2023, and `scalar` does not. `--measure` adds what
// the checks and the measurements of the page need. The variables RUST_TOOLCHAIN and WASM_BINDGEN select other programs.

import { execFileSync } from "node:child_process";
import { statSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const crate = dirname(dirname(fileURLToPath(import.meta.url)));
const workspace = dirname(crate);
const args = process.argv.slice(2);
const measure = args.includes("--measure");
const variants = args.filter((arg) => !arg.startsWith("--"));
const target = "wasm32-unknown-unknown";

for (const variant of variants.length ? variants : ["simd"]) {
  if (!["simd", "scalar"].includes(variant)) {
    throw new Error(`unknown variant ${variant}`);
  }
  // Another directory for each variant, so that building one does not build the other again.
  const targetDir = join(process.env.CARGO_TARGET_DIR ?? join(workspace, "target"), `wasm-${variant}`);
  const cargoArgs = ["build", "--release", "--locked", "--target", target, "-p", "cadeau-wasm"];
  if (measure) {
    cargoArgs.push("--features", "measure");
  }
  execFileSync("rustup", ["run", process.env.RUST_TOOLCHAIN ?? "stable", "cargo", ...cargoArgs], {
    cwd: workspace,
    stdio: "inherit",
    env: {
      ...process.env,
      CARGO_TARGET_DIR: targetDir,
      RUSTFLAGS: variant === "simd" ? "-C target-feature=+simd128" : "",
    },
  });
  const out = join(crate, "pkg", variant);
  execFileSync(
    process.env.WASM_BINDGEN ?? "wasm-bindgen",
    ["--target", "web", "--out-dir", out, join(targetDir, target, "release", "cadeau_wasm.wasm")],
    { stdio: "inherit" },
  );
  console.log(`${variant}: ${statSync(join(out, "cadeau_wasm_bg.wasm")).size} bytes in ${out}`);
}
