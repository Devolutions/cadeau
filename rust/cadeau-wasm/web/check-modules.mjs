// Checks that the modules make the same bytes as the native build, in Node or in a browser.
//
//   cargo run --release -p cadeau-wasm --example test_files --features codecs,play,edit,convert,encode,images,mp4,record,sign,write,desktop -- cadeau-wasm/pkg/test-files
//   node web/build.mjs --module all
//   node web/check-modules.mjs [--browser PROGRAM] [MODULE]...
//
// The browser must be Chromium, Chrome or Edge. It gets a new profile, which is deleted at the end.

import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { extname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

import { MODULES, STORAGES, checkModule } from "./module-checks.js";

const root = new URL("..", import.meta.url);
const { values, positionals } = parseArgs({ allowPositionals: true, options: { browser: { type: "string" } } });
const names = positionals.length ? positionals : MODULES;

function report({ name, kind, count, error }) {
  if (error) {
    console.error(`${name}, ${kind}: ${error}`);
    process.exitCode = 1;
  } else {
    console.log(`${name}, ${kind}: ${count} results are those of the native build`);
  }
}

async function checkInNode() {
  const file = (path) => new Uint8Array(readFileSync(new URL(`pkg/test-files/${path}`, root)));
  for (const name of names) {
    const module = await import(new URL(`pkg/simd-${name}/cadeau_wasm.js`, root));
    module.initSync({ module: readFileSync(new URL(`pkg/simd-${name}/cadeau_wasm_bg.wasm`, root)) });
    for (const kind of ["bytes", "handles"]) {
      try {
        report({ name, kind, count: await checkModule(name, module, file, STORAGES[kind]) });
      } catch (error) {
        report({ name, kind, error: error.stack ?? error });
      }
    }
  }
}

/** Serves the files of the crate. The page posts its results. */
function serve(onResult) {
  const types = { ".html": "text/html", ".js": "text/javascript", ".wasm": "application/wasm" };
  const page = `<!doctype html><script>new Worker("/web/modules-worker.js?modules=${names}", { type: "module" })</script>`;
  const server = createServer(async (request, response) => {
    const { pathname } = new URL(request.url, "http://localhost");
    if (request.method === "POST") {
      const chunks = await request.toArray();
      response.end();
      onResult(JSON.parse(Buffer.concat(chunks)));
      return;
    }
    try {
      // `URL` removes the parts that would go out of the folder.
      const content = pathname === "/" ? page : readFileSync(fileURLToPath(new URL(`.${pathname}`, root)));
      response.writeHead(200, { "Content-Type": types[extname(pathname) || ".html"] ?? "application/octet-stream" });
      response.end(content);
    } catch {
      response.writeHead(404).end();
    }
  });
  return new Promise((resolve) => server.listen(0, "localhost", () => resolve(server)));
}

async function checkInBrowser(program) {
  const MAX_TIME_MS = 120_000;
  const profile = mkdtempSync(join(tmpdir(), "cadeau-wasm-"));
  let finish;
  const end = new Promise((resolve) => (finish = resolve));
  const server = await serve((result) => (result.isDone ? finish() : report(result)));
  const url = `http://localhost:${server.address().port}/`;
  const args = ["--headless=new", `--user-data-dir=${profile}`, "--disable-background-networking", "--no-first-run"];
  const browser = spawn(program, [...args, url], { stdio: "ignore" });
  const stopped = new Promise((resolve) => browser.once("exit", resolve));
  const timer = setTimeout(() => {
    report({ name: "all", kind: "browser", error: "it takes too long" });
    finish();
  }, MAX_TIME_MS);
  const isFinished = await Promise.race([end.then(() => true), stopped.then(() => false)]);
  if (!isFinished) {
    report({ name: "all", kind: "browser", error: "it stopped" });
  }
  clearTimeout(timer);
  browser.kill();
  await stopped;
  server.closeAllConnections();
  server.close();
  try {
    rmSync(profile, { recursive: true, force: true, maxRetries: 20, retryDelay: 100 });
  } catch (error) {
    // Other processes of the browser can still write there for a while. This says nothing about the modules.
    console.warn(`The profile ${profile} is not deleted: ${error.message}`);
  }
}

await (values.browser ? checkInBrowser(values.browser) : checkInNode());
