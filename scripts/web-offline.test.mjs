import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import vm from "node:vm";

const worker = new vm.Script(readFileSync(new URL("../web/offline-worker.js", import.meta.url), "utf8"));
const root = "https://example.org/";
const js = "rustudio-web-ef76543210abcdef.js";
const wasm = "rustudio-web-ef76543210abcdef_bg.wasm";
const boot = "studio-boot.pack.gz";

function setup(onlineFetch) {
  const stores = new Map();
  const hooks = {};
  const files = new Map([
    ["index.html", '<link href="/' + js + '"><link href="./' + wasm + '"><a href="/__rbx/account">'],
    [js, "module"], [wasm, "binary"], [boot, "pack"],
  ]);
  const requests = [];
  let skipWaitingCalled = false;
  let claimCalled = false;
  const selfObj = {
    registration: { scope: root },
    skipWaiting: () => { skipWaitingCalled = true; },
    clients: { claim: async () => { claimCalled = true; } },
    addEventListener: (name, callback) => hooks[name] = callback,
  };
  worker.runInNewContext({
    URL, crypto,
    self: selfObj,
    caches: {
      keys: async () => [...stores.keys()],
      delete: async name => stores.delete(name),
      open: async name => {
        if (!stores.has(name)) stores.set(name, new Map());
        const store = stores.get(name);
        return { put: async (key, value) => store.set(key, value), match: async key => store.get(key)?.clone() };
      },
    },
    fetch: async (url, options) => {
      if (typeof url !== "string") {
        if (onlineFetch) return onlineFetch(url, options);
        throw new Error("offline");
      }
      assert.equal(options.credentials, "omit");
      assert.equal(options.redirect, "error");
      requests.push(url);
      const body = files.get(url.slice(root.length));
      return new Response(body, { status: body ? 200 : 404 });
    },
  });
  return {
    requests, files, stores, hooks,
    lifecycle: () => ({ skipWaitingCalled, claimCalled }),
    async save() {
      let done, result;
      hooks.message({data: "save-shell", ports: [{ postMessage: ok => result = ok }], waitUntil: task => done = task});
      await done;
      return result;
    },
    async read(path, init = {}) {
      let output;
      const request = {url: new URL(path, root).href, method: "GET", headers: new Headers(), ...init};
      hooks.fetch({ request, respondWith: result => output = result });
      return (await output)?.text();
    },
  };
}

test("offline fallback saves only the static editor and boot pack", async () => {
  const app = setup();
  assert.equal(await app.save(), true);
  assert.deepEqual(app.requests, ["index.html", js, wasm, boot].map(name => root + name));
  assert.equal(await app.read("", { mode: "navigate" }), app.files.get("index.html"));
  for (const name of [js, wasm, boot]) assert.equal(await app.read(name), app.files.get(name));
  for (const path of ["?code=abc", "/__rbx/account", "/__mcp/", "/place.rbxl", js + "?private", "https://elsewhere.example/" + wasm]) {
    assert.equal(await app.read(path, {mode: "navigate"}), undefined);
  }
  assert.equal(await app.read(js, { method: "POST" }), undefined);
  assert.equal(await app.read(wasm, { headers: new Headers({range: "bytes=0-12"}) }), undefined);
});

test("an incomplete refresh leaves the previous editor usable", async () => {
  const app = setup();
  assert.equal(await app.save(), true);
  app.files.set(js, "updated");
  app.files.delete(boot);
  assert.equal(await app.save(), false);
  assert.equal(app.stores.size, 1);
  assert.equal(await app.read(js), "module");
  app.files.set(boot, "pack");
  assert.equal(await app.save(), true);
  assert.equal(app.stores.size, 1);
  assert.equal(await app.read(js), "updated");
});

test("falls back to saved cache on 404, 503, and captive-portal HTML for index and boot pack", async () => {
  let nextResponse = null;
  const app = setup(async () => nextResponse);
  assert.equal(await app.save(), true);

  // 503 on index navigation falls back to saved index.html
  nextResponse = new Response("service unavailable", { status: 503 });
  assert.equal(await app.read("", { mode: "navigate" }), app.files.get("index.html"));

  // 404 on boot pack falls back to saved boot pack
  nextResponse = new Response("not found", { status: 404 });
  assert.equal(await app.read(boot), app.files.get(boot));

  // Captive-portal 200 text/html (any header casing) on boot pack falls back to saved boot pack
  nextResponse = new Response("<html>login</html>", {
    status: 200,
    headers: { "content-type": "Text/HTML; charset=utf-8" },
  });
  assert.equal(await app.read(boot), app.files.get(boot));

  // Valid 200 binary boot pack from network is returned
  nextResponse = new Response("fresh-pack", {
    status: 200,
    headers: { "content-type": "application/octet-stream" },
  });
  assert.equal(await app.read(boot), "fresh-pack");
});

test("serves saved content-hashed CODE assets cache-first and cleans up orphaned caches", async () => {
  const networkHits = [];
  const app = setup(async (req) => {
    networkHits.push(req.url);
    return new Response("network-" + req.url, { status: 200 });
  });
  // Seed an orphaned uncommitted cache lacking index.html
  app.stores.set("rustudio-offline-shell-v1-orphan", new Map([[root + js, new Response("stale")]]));
  assert.equal(await app.save(), true);
  assert.equal(app.stores.has("rustudio-offline-shell-v1-orphan"), false);

  // Saved hashed JS/WASM are served cache-first without hitting network
  assert.equal(await app.read(js), "module");
  assert.equal(await app.read(wasm), "binary");
  assert.deepEqual(networkHits, []);

  // Uncached hashed CODE asset falls back to network
  const otherJs = "rustudio-web-1111222233334444.js";
  assert.equal(await app.read(otherJs), "network-" + root + otherJs);
  assert.deepEqual(networkHits, [root + otherJs]);

  // Lifecycle listeners call skipWaiting and clients.claim
  app.hooks.install();
  let activateDone;
  app.hooks.activate({ waitUntil: p => { activateDone = p; } });
  await activateDone;
  assert.deepEqual(app.lifecycle(), { skipWaitingCalled: true, claimCalled: true });
});
