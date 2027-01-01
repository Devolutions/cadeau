// Checks the modules in a worker of a browser, and sends each result to `check-modules.mjs`.

import { STORAGES, checkModule } from "./module-checks.js";

const names = new URLSearchParams(location.search).get("modules").split(",");
const report = (result) => fetch("/result", { method: "POST", body: JSON.stringify(result) });

async function file(path) {
  const response = await fetch(`/pkg/test-files/${path}`);
  if (!response.ok) {
    throw new Error(`${path} is missing`);
  }
  return new Uint8Array(await response.arrayBuffer());
}

/** Files of the private file system of the page. */
async function handles() {
  const folder = await navigator.storage.getDirectory();
  const all = [];
  let count = 0;
  const create = async (data) => {
    const entry = await folder.getFileHandle(`${(count += 1)}`, { create: true });
    const handle = await entry.createSyncAccessHandle();
    all.push(handle);
    handle.truncate(0);
    if (data) {
      handle.write(data, { at: 0 });
    }
    return handle;
  };
  return {
    open: create,
    create,
    read(handle) {
      const data = new Uint8Array(handle.getSize());
      handle.read(data, { at: 0 });
      return data;
    },
    close() {
      all.splice(0).forEach((handle) => handle.close());
    },
  };
}

for (const name of names) {
  const module = await import(`../pkg/simd-${name}/cadeau_wasm.js`);
  await module.default();
  for (const [kind, storage] of Object.entries({ ...STORAGES, "private files": await handles() })) {
    try {
      await report({ name, kind, count: await checkModule(name, module, file, storage) });
    } catch (error) {
      await report({ name, kind, error: String(error?.stack ?? error) });
    }
    storage.close?.();
  }
}
await report({ isDone: true });
