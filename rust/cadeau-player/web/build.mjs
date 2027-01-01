// Builds the player into `pkg`, which has all that a site needs.
//
//   node web/build.mjs
//
// This uses the version of Rust of `cadeau-wasm`. The variables RUST_TOOLCHAIN and WASM_BINDGEN select other programs.

import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, rmSync, statSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const crate = dirname(dirname(fileURLToPath(import.meta.url)));
const workspace = dirname(crate);
const target = "wasm32-unknown-unknown";
// The same directory as `cadeau-wasm`, which shares crates with this one.
const targetDir = join(process.env.CARGO_TARGET_DIR ?? join(workspace, "target"), "wasm-scalar");
const out = join(crate, "pkg");

execFileSync(
  "rustup",
  ["run", process.env.RUST_TOOLCHAIN ?? "1.94.1", "cargo", "build", "--profile", "small", "--locked", "--lib"].concat(
    ["--target", target, "-p", "cadeau-player"],
  ),
  { cwd: workspace, stdio: "inherit", env: { ...process.env, CARGO_TARGET_DIR: targetDir, RUSTFLAGS: "" } },
);
rmSync(out, { recursive: true, force: true });
mkdirSync(out);
execFileSync(
  process.env.WASM_BINDGEN ?? "wasm-bindgen",
  ["--target", "web", "--no-typescript", "--out-dir", out, join(targetDir, target, "small", "cadeau_player.wasm")],
  { stdio: "inherit" },
);
for (const name of ["clear-key", "dom", "list", "player", "recording", "style", "timeline"]) {
  copyFileSync(join(crate, "web", `${name}.js`), join(out, `${name}.js`));
}
copyFileSync(join(crate, "web", "player.d.ts"), join(out, "player.d.ts"));
console.log(`${statSync(join(out, "cadeau_player_bg.wasm")).size} bytes of WebAssembly in ${out}`);
