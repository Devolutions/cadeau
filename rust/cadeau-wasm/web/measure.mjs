// Measures a package in Node, whose engine is the one of Chrome. The result has the form of `examples/speed.rs`: name, best, median and
// first round, in milliseconds.
//
//   node web/build.mjs --module play,encode,images --measure
//   node web/measure.mjs simd-play-encode-images [start of the names of the groups]...

import { readFileSync } from "node:fs";

const [name = "simd", ...starts] = process.argv.slice(2);
const file = (path) => new URL(`../pkg/${name}/${path}`, import.meta.url);
const module = await import(file("cadeau_wasm.js"));
module.initSync({ module: readFileSync(file("cadeau_wasm_bg.wasm")) });
for (const group of module.speedGroups()) {
  if (!starts.length || starts.some((start) => group.startsWith(start))) {
    process.stdout.write(module.runSpeed(group));
  }
}
