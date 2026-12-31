// Serves the example on this computer only, with range requests as a real server would: http://localhost:8124/
//
//   node web/serve.mjs [port] [folder of recordings, at /files/]

import { createReadStream, statSync } from "node:fs";
import { createServer } from "node:http";
import { dirname, extname, join, normalize, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const crate = dirname(dirname(fileURLToPath(import.meta.url)));
const types = {
  ".css": "text/css; charset=utf-8",
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".json": "application/json",
  ".mp4": "video/mp4",
  ".wasm": "application/wasm",
  ".webm": "video/webm",
};

function find(path, files) {
  const roots = [["/web/", join(crate, "web")], ["/pkg/", join(crate, "pkg")]];
  if (files) {
    roots.push(["/files/", resolve(files)]);
  }
  for (const [prefix, root] of roots) {
    const file = normalize(join(root, path.slice(prefix.length)));
    if (path.startsWith(prefix) && file.startsWith(root + sep)) {
      const stats = statSync(file, { throwIfNoEntry: false });
      return stats?.isFile() ? { file, length: stats.size } : undefined;
    }
  }
  return undefined;
}

/** Starts the server. `onRequest` can answer in its place, by returning true. */
export function serve(port, files, onRequest = () => false) {
  const server = createServer((request, response) => {
    if (onRequest(request, response)) {
      return;
    }
    let path;
    try {
      path = decodeURIComponent(new URL(request.url, "http://localhost").pathname);
    } catch {
      response.writeHead(400).end();
      return;
    }
    if (path === "/") {
      response.writeHead(302, { Location: "/web/example.html" }).end();
      return;
    }
    const found = find(path, files);
    if (!found) {
      response.writeHead(404).end();
      return;
    }
    const { file, length } = found;
    const headers = {
      "Accept-Ranges": "bytes",
      "Cache-Control": "no-store",
      "Content-Type": types[extname(file)] ?? "application/octet-stream",
      "X-Content-Type-Options": "nosniff",
    };
    const range = /^bytes=(\d+)-(\d*)$/.exec(request.headers.range ?? "");
    if (!range) {
      response.writeHead(200, { ...headers, "Content-Length": length });
      createReadStream(file).pipe(response);
      return;
    }
    const start = Number(range[1]);
    const end = Math.min(length - 1, range[2] === "" ? Infinity : Number(range[2]));
    if (start > end) {
      response.writeHead(416, { "Content-Range": `bytes */${length}` }).end();
      return;
    }
    response.writeHead(206, {
      ...headers,
      "Content-Length": end - start + 1,
      "Content-Range": `bytes ${start}-${end}/${length}`,
    });
    createReadStream(file, { start, end }).pipe(response);
  });
  return new Promise((resolve) => server.listen(port, "localhost", () => resolve(server)));
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const server = await serve(Number(process.argv[2] ?? 8124), process.argv[3]);
  console.log(`http://localhost:${server.address().port}/`);
}
