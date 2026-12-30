// Compares the checksums of the WebAssembly packages with those of the native build, in Node.
//
//   node web/build.mjs simd scalar --measure
//   node web/check.mjs [simd] [scalar]

import { readFileSync } from "node:fs";
import { Worker, isMainThread, parentPort, workerData } from "node:worker_threads";

const file = (path) => new URL(`../${path}`, import.meta.url);

async function load(variant) {
  const module = await import(file(`pkg/${variant}/cadeau_wasm.js`));
  module.initSync({ module: readFileSync(file(`pkg/${variant}/cadeau_wasm_bg.wasm`)) });
  return module;
}

if (isMainThread) {
  const expected = readFileSync(file("tests/data/checksums.txt"), "utf8").split(/\r?\n/).filter(Boolean);
  const variants = process.argv.length > 2 ? process.argv.slice(2) : ["simd"];
  for (const variant of variants) {
    const { checkGroups } = await load(variant);
    const results = await Promise.all(
      checkGroups().map(
        (group) =>
          new Promise((resolve, reject) => {
            const worker = new Worker(new URL(import.meta.url), { workerData: { variant, group } });
            worker.once("message", resolve);
            worker.once("error", reject);
          }),
      ),
    );
    const lines = results.join("").split("\n").filter(Boolean);
    const differences = expected.flatMap((line, i) => (line === lines[i] ? [] : [`${line}\n  but found ${lines[i]}`]));
    if (differences.length || lines.length !== expected.length) {
      console.error(`${variant}: ${differences.length} of ${expected.length} checksums differ\n${differences.join("\n")}`);
      process.exitCode = 1;
    } else {
      console.log(`${variant}: the ${lines.length} checksums are those of the native build`);
    }
  }
} else {
  const { runChecks } = await load(workerData.variant);
  parentPort.postMessage(runChecks(workerData.group));
}
