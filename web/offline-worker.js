// Opt-in, read-only fallback for a previously downloaded Rustudio editor.
// Only the static editor and boot pack belong here. Account, asset, place,
// session, and proxy traffic must continue to use their ordinary transports.
const root = new URL(self.registration.scope);
const PREFIX = "rustudio-offline-shell-v1-";
const CODE = /^rustudio[-_]web-[a-f0-9]{12,}(?:_bg)?\.(?:js|wasm)$/i;
const INDEX = new URL("index.html", root).href;
const BOOT = new URL("studio-boot.pack.gz", root).href;

self.addEventListener("install", () => self.skipWaiting());
self.addEventListener("activate", event => event.waitUntil(self.clients.claim()));

function shellEntry(request) {
  if (request.method !== "GET") return null;
  const url = new URL(request.url);
  if (url.origin !== root.origin || !url.pathname.startsWith(root.pathname)) return null;
  const name = url.pathname.slice(root.pathname.length);
  if (request.mode === "navigate" && (name === "" || name === "index.html")) {
    return !url.search || url.search === "?offline=1" ? { key: INDEX, cacheFirst: false } : null;
  }
  if (url.search || request.headers.has("range")) return null;
  if (url.href === BOOT) return { key: BOOT, cacheFirst: false };
  if (CODE.test(name)) return { key: url.href, cacheFirst: true };
  return null;
}

async function download(url) {
  const response = await fetch(url, { credentials: "omit", redirect: "error", cache: "no-cache" });
  if (response.status !== 200) throw new Error("Could not download the editor.");
  return response;
}

async function saveShell() {
  for (const old of await caches.keys()) {
    if (!old.startsWith(PREFIX)) continue;
    const oldCache = await caches.open(old);
    if (!(await oldCache.match(INDEX))) await caches.delete(old);
  }
  const page = await download(INDEX);
  const html = await page.clone().text();
  const urls = new Set();
  for (const [, href] of html.matchAll(/\bhref=["']([^"']+)["']/gi)) {
    const url = new URL(href, root);
    if (url.origin === root.origin && !url.search && CODE.test(url.pathname.slice(root.pathname.length))
        && url.pathname.startsWith(root.pathname)) urls.add(url.href);
  }
  if (![".js", ".wasm"].every(ext => [...urls].some(url => url.endsWith(ext)))) {
    throw new Error("No complete editor build found.");
  }
  // The index is the commit marker. Interrupted updates keep the previous build usable.
  const name = PREFIX + crypto.randomUUID();
  const cache = await caches.open(name);
  try {
    for (const url of [...urls, BOOT]) {
      const response = await download(url);
      if ((response.headers.get("content-type") || "").toLowerCase().includes("text/html")) throw new Error("Missing asset");
      await cache.put(url, response);
    }
    await cache.put(INDEX, page);
  } catch (error) {
    await caches.delete(name);
    throw error;
  }
  for (const old of await caches.keys()) {
    if (old.startsWith(PREFIX) && old !== name) await caches.delete(old);
  }
}

let saving;
self.addEventListener("message", event => {
  if (event.data !== "save-shell" || !event.ports[0]) return;
  saving ??= saveShell().finally(() => { saving = undefined; });
  event.waitUntil(saving.then(
    () => event.ports[0].postMessage(true),
    () => event.ports[0].postMessage(false),
  ));
});

async function matchSaved(key) {
  for (const name of (await caches.keys()).reverse()) {
    if (!name.startsWith(PREFIX)) continue;
    const cache = await caches.open(name);
    if (!(await cache.match(INDEX))) continue;
    const response = await cache.match(key);
    if (response) return response;
  }
  return null;
}

async function fallback(key) {
  const response = await matchSaved(key);
  if (response) return response;
  throw new Error("No saved Rustudio editor");
}

function isValidNetworkResponse(key, response) {
  if (!response.ok) return false;
  if (key === BOOT && (response.headers.get("content-type") || "").toLowerCase().includes("text/html")) return false;
  return true;
}

self.addEventListener("fetch", event => {
  const entry = shellEntry(event.request);
  if (!entry) return;
  if (entry.cacheFirst) {
    event.respondWith(matchSaved(entry.key).then(cached => cached || fetch(event.request)));
    return;
  }
  event.respondWith(
    fetch(event.request)
      .then(response => isValidNetworkResponse(entry.key, response)
        ? response
        : fallback(entry.key).catch(() => response))
      .catch(() => fallback(entry.key)),
  );
});
