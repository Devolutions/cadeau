// Runs the checks and the measurements outside of the thread of the page.

const modules = new Map();

function load(variant) {
  if (!modules.has(variant)) {
    modules.set(
      variant,
      import(`../pkg/${variant}/cadeau_wasm.js`).then(async (module) => {
        await module.default();
        return module;
      }),
    );
  }
  return modules.get(variant);
}

addEventListener("message", async ({ data: { id, variant, action, group } }) => {
  try {
    postMessage({ id, result: (await load(variant))[action](group) });
  } catch (error) {
    postMessage({ id, error: String(error) });
  }
});
