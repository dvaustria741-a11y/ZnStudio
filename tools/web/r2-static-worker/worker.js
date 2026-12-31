// Cloudflare Worker serving Rustudio Web static assets (WASM, JS, Studio packs,
// rbx-assets) directly from R2 with edge caching and automatic origin fallback.
//
// Pre-compressed `.br` and `.gz` variants are uploaded alongside raw assets with
// custom metadata `uncompressedLength`, so the browser gets Brotli downloads
// plus `X-Uncompressed-Length` for the boot progress bar without touching the
// origin VPS or cloudflared.

const MIME = {
  ".wasm": "application/wasm",
  ".js": "application/javascript; charset=utf-8",
  ".mjs": "application/javascript; charset=utf-8",
  ".html": "text/html; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".svg": "image/svg+xml",
  ".json": "application/json",
  ".webmanifest": "application/manifest+json; charset=utf-8",
  ".gz": "application/octet-stream",
  ".rbxm": "application/octet-stream",
  ".rbxl": "application/octet-stream",
  ".bin": "application/octet-stream",
};

const SKIP_ENCODING_EXT = new Set([".gz", ".png", ".jpg", ".jpeg", ".webp", ".apk", ".br"]);

function extOf(pathname) {
  const dot = pathname.lastIndexOf(".");
  const slash = pathname.lastIndexOf("/");
  if (dot <= slash) return "";
  return pathname.slice(dot).toLowerCase();
}

function cacheControlFor(pathname) {
  if (
    /\/rustudio-web-[0-9a-f]{10,}(_bg)?\.(wasm|js)$/.test(pathname) ||
    pathname.startsWith("/rbx-assets/")
  ) {
    return "public, max-age=31536000, immutable";
  }
  if (pathname.endsWith(".pack.gz") || pathname === "/DataModelPatch.rbxm") {
    return "public, max-age=14400, s-maxage=86400";
  }
  return "public, max-age=3600";
}

function pickEncodings(acceptEncoding, ext) {
  if (SKIP_ENCODING_EXT.has(ext)) return [null];
  const ae = (acceptEncoding || "").toLowerCase();
  const order = [];
  if (ae.includes("br")) order.push("br");
  if (ae.includes("gzip")) order.push("gzip");
  order.push(null);
  return order;
}

function etagMatches(ifNoneMatch, etag) {
  if (!ifNoneMatch || !etag) return false;
  const clean = (s) => s.trim().replace(/^W\//, "");
  const target = clean(etag);
  return ifNoneMatch.split(",").some((part) => {
    const p = clean(part);
    return p === "*" || p === target;
  });
}

export default {
  async fetch(request, env, ctx) {
    if (request.method !== "GET" && request.method !== "HEAD") {
      return fetch(request);
    }

    const url = new URL(request.url);
    const pathname = url.pathname;
    const key = pathname.replace(/^\/+/, "");
    if (!key || key.includes("..")) {
      return fetch(request);
    }

    const ext = extOf(pathname);
    const candidates = pickEncodings(request.headers.get("Accept-Encoding"), ext);
    const cache = caches.default;
    const isHead = request.method === "HEAD";
    const hasRange = request.headers.has("Range");

    // Try Cloudflare edge cache first for non-Range requests.
    if (!hasRange) {
      for (const enc of candidates) {
        const cacheUrl = new URL(`https://r2-cache.web.rustudio.org/v2/${enc || "raw"}/${key}`);
        const cached = await cache.match(cacheUrl);
        if (cached) {
          const etag = cached.headers.get("ETag");
          if (etagMatches(request.headers.get("If-None-Match"), etag)) {
            return new Response(null, {
              status: 304,
              headers: {
                ETag: etag,
                "Cache-Control": cached.headers.get("Cache-Control") || cacheControlFor(pathname),
                Vary: "Accept-Encoding",
                "X-Rustudio-Static": "r2-cache",
              },
            });
          }
          const hdrs = new Headers(cached.headers);
          const storedEnc = hdrs.get("X-R2-Encoding");
          hdrs.delete("X-R2-Encoding");
          hdrs.set("X-Rustudio-Static", "r2-cache");
          const respInit = { status: cached.status, headers: hdrs };
          if (storedEnc) {
            hdrs.set("Content-Encoding", storedEnc);
            respInit.encodeBody = "manual";
          }
          return new Response(isHead ? null : cached.body, respInit);
        }
      }
    }

    // Cache miss — look up pre-compressed variant or raw key in R2.
    let obj = null;
    let chosenEnc = null;
    for (const enc of candidates) {
      const r2Key = enc ? `${key}.${enc}` : key;
      if (isHead) {
        obj = await env.STATIC_BUCKET.head(r2Key);
      } else if (hasRange) {
        obj = await env.STATIC_BUCKET.get(r2Key, { range: request.headers });
      } else {
        obj = await env.STATIC_BUCKET.get(r2Key);
      }
      if (obj) {
        chosenEnc = enc;
        break;
      }
    }

    // Transparent fallback to origin VPS if not yet uploaded to R2.
    if (!obj) {
      return fetch(request);
    }

    const etag = obj.httpEtag;
    const cacheControl = cacheControlFor(pathname);
    if (!hasRange && etagMatches(request.headers.get("If-None-Match"), etag)) {
      return new Response(null, {
        status: 304,
        headers: {
          ETag: etag,
          "Cache-Control": cacheControl,
          Vary: "Accept-Encoding",
          "X-Rustudio-Static": "r2",
        },
      });
    }

    const headers = new Headers();
    headers.set("Content-Type", obj.httpMetadata?.contentType || MIME[ext] || "application/octet-stream");
    headers.set("Cache-Control", cacheControl);
    headers.set("ETag", etag);
    headers.set("Vary", "Accept-Encoding");
    headers.set("X-Rustudio-Static", "r2");

    let status = 200;
    if (hasRange && obj.range && "offset" in obj.range && "length" in obj.range) {
      status = 206;
      const start = obj.range.offset;
      const end = start + obj.range.length - 1;
      headers.set("Content-Range", `bytes ${start}-${end}/${obj.size}`);
      headers.set("Content-Length", String(obj.range.length));
      headers.set("Accept-Ranges", "bytes");
    } else {
      headers.set("Content-Length", String(obj.size));
      if (!chosenEnc) {
        headers.set("Accept-Ranges", "bytes");
      }
    }

    const respInit = { status, headers };
    if (chosenEnc) {
      headers.set("Content-Encoding", chosenEnc);
      respInit.encodeBody = "manual";
      let rawLen = obj.customMetadata?.uncompressedLength;
      if (!rawLen) {
        const rawHead = await env.STATIC_BUCKET.head(key);
        if (rawHead?.size) rawLen = String(rawHead.size);
      }
      if (rawLen) {
        headers.set("X-Uncompressed-Length", rawLen);
      }
    }

    if (isHead) {
      return new Response(null, respInit);
    }

    // Stream straight to client while teeing a copy into Cloudflare's edge cache
    // for full (non-Range) 200 responses. Store pre-compressed bytes opaque in
    // Cache API (without Content-Encoding, carrying X-R2-Encoding instead) so
    // Cloudflare Cache API never decompresses and re-compresses the 69 MB WASM.
    if (!hasRange && status === 200 && obj.body) {
      const [clientBody, cacheBody] = obj.body.tee();
      const cacheUrl = new URL(`https://r2-cache.web.rustudio.org/v2/${chosenEnc || "raw"}/${key}`);
      const cacheHdrs = new Headers(headers);
      if (chosenEnc) {
        cacheHdrs.delete("Content-Encoding");
        cacheHdrs.set("X-R2-Encoding", chosenEnc);
      }
      ctx.waitUntil(
        cache.put(cacheUrl, new Response(cacheBody, { status: 200, headers: cacheHdrs })).catch(() => {})
      );
      return new Response(clientBody, respInit);
    }

    return new Response(obj.body, respInit);
  },
};
