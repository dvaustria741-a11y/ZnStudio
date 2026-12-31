#!/usr/bin/env node
/**
 * Fast static web server for Rustudio Web (`dist/`).
 * Serves pre-compressed `.br` (Brotli) / `.gz` (Gzip) assets with proper
 * `Content-Encoding`, `Vary: Accept-Encoding`, MIME types, and immutable
 * caching on content-hashed WASM/JS/asset files.
 */
import crypto from "node:crypto";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { attachUdpRelay } from "./tc-udp-relay.mjs";
import { createRbxWsRelay } from "./rbx-ws-relay.mjs";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const DIST = path.resolve(process.env.DIST_DIR || path.join(ROOT, "dist"));
const ANDROID_DIR = path.resolve(process.env.ANDROID_DIR || path.join(ROOT, "android"));
const STUDIO_PACKS_DIRS = [
  process.env.STUDIO_PACKS_DIR ? path.resolve(process.env.STUDIO_PACKS_DIR) : null,
  path.join(ROOT, "studio-packs"),
  path.join(ROOT, "web"),
  DIST,
].filter(Boolean);
const PORT = Number(process.env.PORT || 8088);
const HOSTS = (process.env.HOSTS || "0.0.0.0").split(",").filter(Boolean);
const DIAG_LOG_PATH = process.env.DISABLE_DIAG_LOG === "1" ? null : path.join(os.tmpdir(), "rsw-diag.log");
const DIAG_MAX_LOG_BYTES = 4 * 1024 * 1024;
const DIAG_RATE_WINDOW_MS = 60_000;
const DIAG_RATE_LIMIT = 120;
const DIAG_MAX_BYTES = 16 * 1024;
const DIAG_MAX_LINES = 60;
const diagRate = new Map();

function envPositiveInt(name, fallback, min = 1) {
  const raw = Number(process.env[name]);
  return Number.isFinite(raw) && raw >= min ? Math.floor(raw) : fallback;
}

function resolveDebugReportsDir() {
  if (process.env.DISABLE_DEBUG_REPORTS === "1") return null;
  const explicit = (process.env.DEBUG_REPORTS_DIR || "").trim();
  if (explicit) return path.resolve(explicit);
  const stateDir = (process.env.STATE_DIRECTORY || "")
    .split(":")
    .map((s) => s.trim())
    .find(Boolean);
  if (stateDir) {
    return path.basename(stateDir) === "rustudio-debug-reports"
      ? path.resolve(stateDir)
      : path.join(path.resolve(stateDir), "debug-reports");
  }
  const vpsStateDir = "/var/lib/rustudio-web";
  try {
    fs.accessSync(vpsStateDir, fs.constants.W_OK);
    return path.join(vpsStateDir, "debug-reports");
  } catch {}
  return path.join(os.tmpdir(), "rsw-debug-reports");
}

const DEBUG_REPORTS_DIR = resolveDebugReportsDir();
const DEBUG_REPORT_RATE_WINDOW_MS = 60_000;
const DEBUG_REPORT_RATE_LIMIT = envPositiveInt("DEBUG_REPORT_RATE_LIMIT", 30, 1);
const DEBUG_REPORT_MAX_BATCH_BYTES = 64 * 1024;
const DEBUG_REPORT_MAX_BATCH_LINES = 200;
const DEBUG_REPORT_MAX_FILE_BYTES = envPositiveInt("DEBUG_REPORT_MAX_FILE_BYTES", 512 * 1024, 1024);
const DEBUG_REPORT_MAX_FILES = envPositiveInt("DEBUG_REPORT_MAX_FILES", 2500, 1);
const DEBUG_REPORT_MAX_TOTAL_BYTES = envPositiveInt("DEBUG_REPORT_MAX_TOTAL_BYTES", 64 * 1024 * 1024, 4096);
const debugReportRate = new Map();

function rateAllow(bucket, ip, windowMs, limit) {
  const now = Date.now();
  let rec = bucket.get(ip);
  if (!rec || now - rec.t > windowMs) {
    rec = { t: now, n: 0 };
    bucket.set(ip, rec);
    if (bucket.size > 2048) {
      for (const [k, v] of bucket) {
        if (now - v.t > windowMs) bucket.delete(k);
      }
    }
  }
  rec.n += 1;
  return rec.n <= limit;
}

function diagAllow(ip) {
  return rateAllow(diagRate, ip, DIAG_RATE_WINDOW_MS, DIAG_RATE_LIMIT);
}

function debugReportAllow(ip) {
  return rateAllow(debugReportRate, ip, DEBUG_REPORT_RATE_WINDOW_MS, DEBUG_REPORT_RATE_LIMIT);
}

function isManualDebugReportRequest(req) {
  const ua = String(req.headers["user-agent"] || "").trim();
  // Manual Help > Send Debug Report (Desktop, iOS, Android) uses `rustudio/<ver>`,
  // whereas mobile auto-telemetry uses `rustudio-ios/<ver>` / `rustudio-android/<ver>`
  // and web auto-logging uses a browser User-Agent.
  return /^rustudio\/\d/i.test(ua);
}

function sanitizeReportId(raw) {
  return String(raw || "")
    .trim()
    .replace(/[^a-zA-Z0-9_-]/g, "")
    .slice(0, 32);
}

function extractReportId(req, cleanBody) {
  const fromHeader = sanitizeReportId(req.headers["x-report-id"]);
  if (fromHeader) return fromHeader;
  for (const line of cleanBody.split(/\r?\n/)) {
    const m = /^\[([a-zA-Z0-9_-]{1,32})\]\s+\[/.exec(line.trim());
    if (m && m[1]) return m[1];
  }
  return `anon-${crypto.randomBytes(2).toString("hex")}`;
}

function utcYmd(date) {
  const y = date.getUTCFullYear();
  const m = String(date.getUTCMonth() + 1).padStart(2, "0");
  const d = String(date.getUTCDate()).padStart(2, "0");
  return `${y}${m}${d}`;
}

function resolveReportFilePath(dir, reportId, now) {
  const todayPath = path.join(dir, `${utcYmd(now)}-${reportId}.txt`);
  if (fs.existsSync(todayPath)) return todayPath;
  const yesterday = new Date(now.getTime() - 86_400_000);
  const yesterdayPath = path.join(dir, `${utcYmd(yesterday)}-${reportId}.txt`);
  try {
    const st = fs.statSync(yesterdayPath);
    if (now.getTime() - st.mtimeMs < 10 * 60_000) return yesterdayPath;
  } catch {}
  return todayPath;
}

function pruneDebugReports(dir, keepPath) {
  let entries;
  try {
    entries = fs.readdirSync(dir);
  } catch {
    return;
  }
  const files = [];
  let totalBytes = 0;
  for (const name of entries) {
    if (!name.endsWith(".txt")) continue;
    const full = path.join(dir, name);
    try {
      const st = fs.statSync(full);
      if (!st.isFile()) continue;
      files.push({ full, size: st.size, mtimeMs: st.mtimeMs, name });
      totalBytes += st.size;
    } catch {}
  }
  if (files.length <= DEBUG_REPORT_MAX_FILES && totalBytes <= DEBUG_REPORT_MAX_TOTAL_BYTES) {
    return;
  }
  files.sort((a, b) => a.mtimeMs - b.mtimeMs || a.name.localeCompare(b.name));
  let remaining = files.length;
  for (const f of files) {
    if (remaining <= DEBUG_REPORT_MAX_FILES && totalBytes <= DEBUG_REPORT_MAX_TOTAL_BYTES) break;
    if (f.full === keepPath && remaining > 1) continue;
    try {
      fs.unlinkSync(f.full);
      remaining -= 1;
      totalBytes -= f.size;
    } catch {}
  }
}

function saveManualDebugReport(req, body) {
  if (!DEBUG_REPORTS_DIR) return { saved: false, reportId: "" };
  const clean = scrubSecrets(body.trim());
  if (!clean) return { saved: false, reportId: "" };
  const reportId = extractReportId(req, clean);
  const lines = clean
    .split(/\r?\n/)
    .filter(Boolean)
    .slice(0, DEBUG_REPORT_MAX_BATCH_LINES)
    .map((l) => l.slice(0, 1500));
  if (lines.length === 0) return { saved: false, reportId };

  fs.mkdirSync(DEBUG_REPORTS_DIR, { recursive: true, mode: 0o750 });
  const now = new Date();
  const filePath = resolveReportFilePath(DEBUG_REPORTS_DIR, reportId, now);
  if (!isInsideDir(DEBUG_REPORTS_DIR, filePath)) {
    throw new Error("Invalid report path");
  }

  let existingSize = 0;
  let isNew = true;
  try {
    existingSize = fs.statSync(filePath).size;
    isNew = false;
  } catch {}
  if (existingSize >= DEBUG_REPORT_MAX_FILE_BYTES) {
    return { saved: true, capped: true, reportId, filePath };
  }

  const ts = now.toISOString();
  const safeUa = scrubSecrets(String(req.headers["user-agent"] || "unknown"))
    .replace(/[\r\n]+/g, " ")
    .slice(0, 120);
  let out = (isNew ? `# received=${ts} ua=${safeUa}\n` : "") + lines.join("\n") + "\n";
  const remaining = DEBUG_REPORT_MAX_FILE_BYTES - existingSize;
  if (Buffer.byteLength(out, "utf8") > remaining) {
    const marker = "\n# [truncated: per-report size limit reached]\n";
    let budget = Math.max(0, remaining - Buffer.byteLength(marker, "utf8"));
    const rawBuf = Buffer.from(out, "utf8");
    while (budget > 0 && budget < rawBuf.length && (rawBuf[budget] & 0xc0) === 0x80) {
      budget -= 1;
    }
    out = budget > 0 ? rawBuf.subarray(0, budget).toString("utf8") + marker : "";
  }
  if (!out) return { saved: true, capped: true, reportId, filePath };

  fs.appendFileSync(filePath, out, { mode: 0o640 });
  if (isNew) {
    console.log(
      `[debug-report ${ts}] saved id=${reportId} file=${path.basename(filePath)} bytes=${Buffer.byteLength(out, "utf8")}`,
    );
  }
  pruneDebugReports(DEBUG_REPORTS_DIR, filePath);
  return { saved: true, reportId, filePath };
}

function scrubSecrets(text) {
  return String(text || "")
    .replace(/\.ROBLOSECURITY=[^\s;"']+/gi, ".ROBLOSECURITY=[REDACTED]")
    .replace(/_\|WARNING:-DO-NOT-SHARE-THIS[^\s"'&;]+/g, "[REDACTED_ROBLOSECURITY]")
    .replace(/(authorization\s*:\s*bearer\s+)[^\s;"',]+/gi, "$1[REDACTED]")
    .replace(/(authorization\s*:\s*)[^\r\n]+/gi, "$1[REDACTED]")
    .replace(/((?:set-)?cookie\s*:\s*)[^\r\n]+/gi, "$1[REDACTED]")
    .replace(/(x-csrf-token\s*:\s*)[^\s;"',]+/gi, "$1[REDACTED]");
}

function appendDiagLog(line) {
  if (!DIAG_LOG_PATH) return;
  try {
    if (fs.existsSync(DIAG_LOG_PATH) && fs.statSync(DIAG_LOG_PATH).size > DIAG_MAX_LOG_BYTES) {
      fs.renameSync(DIAG_LOG_PATH, DIAG_LOG_PATH + ".1");
    }
    fs.appendFileSync(DIAG_LOG_PATH, line);
  } catch {}
}

function isInsideDir(baseDir, candidate) {
  return candidate === baseDir || candidate.startsWith(baseDir + path.sep);
}

function isStudioPackPath(rel) {
  return (
    /^studio-[a-z0-9_-]+\.pack\.gz$/i.test(rel) ||
    rel === "DataModelPatch.rbxm" ||
    rel.startsWith("rbx-assets/")
  );
}

function resolveStaticFile(rel) {
  if (rel.startsWith("android/")) {
    const sub = rel.slice("android/".length);
    const full = path.resolve(ANDROID_DIR, sub);
    if (!isInsideDir(ANDROID_DIR, full)) return null;
    try {
      if (fs.existsSync(full) && fs.statSync(full).isFile()) {
        return full;
      }
    } catch {}
    return null;
  }
  const dirs = isStudioPackPath(rel)
    ? STUDIO_PACKS_DIRS
    : rel === "android-og.png"
      ? [DIST, path.join(ROOT, "web")]
      : [DIST];
  for (const baseDir of dirs) {
    const full = path.resolve(baseDir, rel);
    if (!isInsideDir(baseDir, full)) continue;
    try {
      if (fs.existsSync(full) && fs.statSync(full).isFile()) {
        return full;
      }
    } catch {}
  }
  return null;
}

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "application/javascript; charset=utf-8",
  ".mjs": "application/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".wasm": "application/wasm",
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".svg": "image/svg+xml",
  ".json": "application/json",
  ".webmanifest": "application/manifest+json; charset=utf-8",
  ".gz": "application/octet-stream",
  ".bin": "application/octet-stream",
  ".apk": "application/vnd.android.package-archive",
};

function cacheHeader(urlPath) {
  if (
    urlPath === "/" ||
    urlPath === "/index.html" ||
    urlPath === "/offline-worker.js" ||
    urlPath === "/android/latest.json"
  ) {
    // Always fetch fresh index.html, offline service worker, and Android update manifest.
    return "no-cache, no-store, must-revalidate";
  }
  if (urlPath.endsWith(".pack.gz") || urlPath === "/DataModelPatch.rbxm") {
    return process.env.PACKS_CACHE_CONTROL || "no-cache";
  }
  // Content-hashed trunk outputs + immutable asset files
  if (
    /-[0-9a-f]{12,}(_bg)?\.(wasm|js|png)$/.test(urlPath) ||
    urlPath.startsWith("/rbx-assets/")
  ) {
    return "public, max-age=31536000, immutable";
  }
  return "public, max-age=3600";
}

const RBX_HOST_RE = /^([a-z0-9-]+\.)+(roblox\.com|rbxcdn\.com)$/i;
const ROBLOX_COOKIE_HOST_RE = /^([a-z0-9-]+\.)+roblox\.com$/i;
const PRESIGNED_S3_HOST_RE =
  /^([a-z0-9-]+\.)+s3(?:[.-](?:us|eu|ap|ca|sa|me|af|il)-[a-z0-9-]+-\d+)?\.amazonaws\.com$/i;
const MAX_PROXY_REDIRECTS = 5;
const MAX_PROXY_RESPONSE_BYTES = 128 * 1024 * 1024;
const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308]);
const PROXY_ALLOWED_ORIGINS = new Set(
  (process.env.ALLOWED_ORIGINS || "https://web.rustudio.org,https://rustudio.org")
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean),
);

function isProxyOriginAllowed(origin, req) {
  if (!origin) return true;
  if (origin === requestPublicOrigin(req) || PROXY_ALLOWED_ORIGINS.has(origin)) return true;
  if (req.headers.host) {
    const directOrigin = `${req.socket?.encrypted ? "https" : "http"}://${req.headers.host}`;
    if (origin === directOrigin) return true;
  }
  return false;
}

function isAllowedProxyTarget(url, method) {
  if (url.protocol !== "https:" || url.username || url.password || url.port) return false;
  const host = url.hostname.toLowerCase();
  if (RBX_HOST_RE.test(host)) return true;
  return (
    (method === "GET" || method === "HEAD") &&
    PRESIGNED_S3_HOST_RE.test(host) &&
    url.searchParams.has("X-Amz-Signature")
  );
}

async function handleRbxProxy(req, res, rawUrl) {
  const origin = typeof req.headers.origin === "string" ? req.headers.origin.trim() : "";
  const secFetchSite = String(req.headers["sec-fetch-site"] || "").toLowerCase();
  if (
    !isProxyOriginAllowed(origin, req) ||
    (secFetchSite === "cross-site" && (!origin || !PROXY_ALLOWED_ORIGINS.has(origin)))
  ) {
    res.writeHead(403, { "Content-Type": "text/plain" });
    res.end("Forbidden origin");
    return;
  }

  const secFetchMode = String(req.headers["sec-fetch-mode"] || "").toLowerCase();
  const secFetchDest = String(req.headers["sec-fetch-dest"] || "").toLowerCase();
  if (
    secFetchMode === "navigate" ||
    (secFetchDest && !["empty", "image", "audio", "video", "font"].includes(secFetchDest))
  ) {
    res.writeHead(403, { "Content-Type": "text/plain" });
    res.end("Unsupported proxy destination");
    return;
  }

  // Format: /__rbx/<host>/<path>?<query>
  let parsedUrl;
  try {
    parsedUrl = new URL(rawUrl, "http://localhost");
  } catch {
    res.writeHead(400, { "Content-Type": "text/plain" });
    res.end("Invalid proxy URL");
    return;
  }
  const rest = parsedUrl.pathname.slice("/__rbx/".length);
  const slash = rest.indexOf("/");
  const host = (slash === -1 ? rest : rest.slice(0, slash)).toLowerCase();
  const upstreamPath = slash === -1 ? "/" : rest.slice(slash);
  const method = (req.method || "GET").toUpperCase();
  const isPresignedS3Get =
    (method === "GET" || method === "HEAD") &&
    PRESIGNED_S3_HOST_RE.test(host) &&
    parsedUrl.searchParams.has("X-Amz-Signature");
  if (!RBX_HOST_RE.test(host) && !isPresignedS3Get) {
    res.writeHead(403, { "Content-Type": "text/plain" });
    res.end("Disallowed proxy host");
    return;
  }

  const targetUrl = `https://${host}${upstreamPath}${parsedUrl.search}`;
  let bodyBuf = null;
  if (method !== "GET" && method !== "HEAD") {
    const chunks = [];
    let total = 0;
    for await (const chunk of req) {
      total += chunk.length;
      if (total > 64 * 1024 * 1024) {
        res.writeHead(413);
        res.end("Payload too large");
        return;
      }
      chunks.push(chunk);
    }
    bodyBuf = Buffer.concat(chunks);
  }

  const reqUa = String(req.headers["x-rbx-user-agent"] || "")
    .replace(/[\r\n]+/g, " ")
    .trim()
    .slice(0, 180);
  const allowedUa =
    reqUa.startsWith("RobloxStudio/WinInet") || reqUa.startsWith("Roblox/WinInet")
      ? reqUa
      : host === "gamejoin.roblox.com" || host === "gamepersistence.roblox.com"
        ? "RobloxStudio/WinInet"
        : "Roblox/WinInet";

  const headers = {
    "User-Agent": allowedUa,
    Accept: String(req.headers["accept"] || "*/*"),
  };
  if (req.headers["content-type"]) {
    headers["Content-Type"] = String(req.headers["content-type"]);
  }
  if (req.headers["x-csrf-token"]) {
    headers["x-csrf-token"] = String(req.headers["x-csrf-token"]);
  }
  if (req.headers["robloxctx-authenticated-userid"]) {
    headers["robloxctx-authenticated-userid"] = String(req.headers["robloxctx-authenticated-userid"]).trim();
  }
  // Forward Roblox Studio DataStore / MemoryStore / persistence headers.
  const EXTRA_REQ_HEADERS = [
    "roblox-place-id",
    "roblox-universe-id",
    "requester",
    "playercount",
    "rbx-use-universe-rate-limiting",
    "content-md5",
    "if-match",
    "if-none-match",
  ];
  for (const h of EXTRA_REQ_HEADERS) {
    if (req.headers[h] != null) {
      headers[h] = String(req.headers[h]);
    }
  }
  for (const [k, v] of Object.entries(req.headers)) {
    if (k.startsWith("roblox-object-") && v != null) {
      headers[k] = String(v);
    }
  }
  if (!isPresignedS3Get && req.headers["x-rbx-cookie"]) {
    headers["Cookie"] = `.ROBLOSECURITY=${String(req.headers["x-rbx-cookie"]).trim()}`;
  }

  try {
    let currentUrl = targetUrl;
    let currentMethod = method;
    let currentBody = bodyBuf && bodyBuf.length > 0 ? bodyBuf : method === "POST" ? "" : undefined;
    const currentHeaders = new Headers(headers);
    let upstream;

    for (let hop = 0; ; hop++) {
      upstream = await fetch(currentUrl, {
        method: currentMethod,
        headers: currentHeaders,
        body: currentMethod !== "GET" && currentMethod !== "HEAD" ? currentBody : undefined,
        redirect: "manual",
      });

      const location = upstream.headers.get("location");
      if (!REDIRECT_STATUSES.has(upstream.status) || !location) {
        break;
      }
      upstream.body?.cancel?.().catch(() => {});
      if (hop >= MAX_PROXY_REDIRECTS) {
        res.writeHead(502, { "Content-Type": "text/plain" });
        res.end("Too many proxy redirects");
        return;
      }

      let nextUrl;
      try {
        nextUrl = new URL(location, currentUrl);
      } catch {
        res.writeHead(502, { "Content-Type": "text/plain" });
        res.end("Invalid redirect location");
        return;
      }

      let nextMethod = currentMethod;
      if (
        (upstream.status === 303 && currentMethod !== "GET" && currentMethod !== "HEAD") ||
        ((upstream.status === 301 || upstream.status === 302) && currentMethod === "POST")
      ) {
        nextMethod = "GET";
        currentBody = undefined;
        currentHeaders.delete("Content-Type");
        currentHeaders.delete("Content-Length");
      }

      if (!isAllowedProxyTarget(nextUrl, nextMethod)) {
        res.writeHead(403, { "Content-Type": "text/plain" });
        res.end("Disallowed redirect host");
        return;
      }

      if (!ROBLOX_COOKIE_HOST_RE.test(nextUrl.hostname)) {
        currentHeaders.delete("Cookie");
        currentHeaders.delete("x-csrf-token");
      }

      currentUrl = nextUrl.toString();
      currentMethod = nextMethod;
    }

    const declaredLength = Number(upstream.headers.get("content-length"));
    if (Number.isFinite(declaredLength) && declaredLength > MAX_PROXY_RESPONSE_BYTES) {
      upstream.body?.cancel?.().catch(() => {});
      res.writeHead(502, { "Content-Type": "text/plain" });
      res.end("Upstream response too large");
      return;
    }

    // Proxy responses are data for the editor, never active documents.
    const outHeaders = {
      "Cache-Control": "no-store",
      "Content-Security-Policy": "sandbox; default-src 'none'; frame-ancestors 'none'",
      "X-Content-Type-Options": "nosniff",
      "Content-Disposition": "attachment",
      "Content-Type": "application/octet-stream",
    };
    const ct = upstream.headers.get("content-type");
    if (ct && /^(?:application\/json|text\/plain|image\/(?:png|jpeg|webp|gif))(?:;|$)/i.test(ct)) {
      outHeaders["Content-Type"] = ct;
    }
    const csrf = upstream.headers.get("x-csrf-token");
    if (csrf) outHeaders["x-csrf-token"] = csrf;
    const chal = upstream.headers.get("rblx-challenge-id");
    if (chal) outHeaders["rblx-challenge-id"] = chal;
    const verNum = upstream.headers.get("roblox-assetversionnumber");
    if (verNum) outHeaders["roblox-assetversionnumber"] = verNum;
    for (const [k, v] of upstream.headers.entries()) {
      const kl = k.toLowerCase();
      if (
        kl === "etag" ||
        kl === "content-md5" ||
        kl === "retry-after" ||
        kl.startsWith("roblox-object-")
      ) {
        outHeaders[kl] = v;
      }
    }

    const setCookies =
      typeof upstream.headers.getSetCookie === "function"
        ? upstream.headers.getSetCookie()
        : (upstream.headers.get("set-cookie") || "").split(/,(?=[^;]+=)/);
    for (const c of setCookies) {
      const m = /^\s*\.ROBLOSECURITY=([^;]+)/.exec(c);
      if (m && m[1] && m[1].trim()) {
        outHeaders["x-rbx-set-cookie"] = m[1].trim();
        break;
      }
    }

    res.writeHead(upstream.status, outHeaders);
    if (method === "HEAD" || !upstream.body) {
      upstream.body?.cancel?.().catch(() => {});
      res.end();
      return;
    }

    const reader = upstream.body.getReader();
    let totalBytes = 0;
    const onClose = () => {
      reader.cancel().catch(() => {});
    };
    res.on("close", onClose);
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) break;
        totalBytes += value.byteLength;
        if (totalBytes > MAX_PROXY_RESPONSE_BYTES) {
          await reader.cancel().catch(() => {});
          res.destroy(new Error("Upstream response too large"));
          return;
        }
        if (!res.write(value)) {
          await new Promise((resolve) => {
            res.once("drain", resolve);
            res.once("close", resolve);
          });
          if (res.destroyed || res.writableEnded) {
            await reader.cancel().catch(() => {});
            return;
          }
        }
      }
      res.end();
    } finally {
      res.off("close", onClose);
    }
  } catch (err) {
    if (!res.headersSent) {
      res.writeHead(502, { "Content-Type": "text/plain" });
      res.end(`Roblox proxy error: ${err?.message || err}`);
    } else {
      res.destroy();
    }
  }
}

const LINK_PREVIEW_BOT_RE =
  /\b(Discordbot|Twitterbot|Slackbot|TelegramBot|WhatsApp|facebookexternalhit|Facebot|LinkedInBot|Embedly|Applebot|SkypeUriPreview|vkShare|Pinterest|Snapchat|Iframely|Bluesky|BskyBot|Synapse|Matrix)\b/i;

function isLinkPreviewBot(req) {
  return LINK_PREVIEW_BOT_RE.test(String(req.headers["user-agent"] || ""));
}

function escapeHtmlAttr(value) {
  return String(value ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;")
    .replace(/\r?\n/g, "&#10;");
}

function requestPublicOrigin(req) {
  const configured = process.env.PUBLIC_ORIGIN || process.env.MCP_PUBLIC_ORIGIN;
  if (configured) return String(configured).replace(/\/+$/, "");
  const host = String(req.headers["x-forwarded-host"] || req.headers.host || "web.rustudio.org")
    .split(",")[0]
    .trim();
  const protoHeader = String(req.headers["x-forwarded-proto"] || "").split(",")[0].trim().toLowerCase();
  let proto = protoHeader === "https" || protoHeader === "http" ? protoHeader : "";
  if (!proto && req.headers["cf-visitor"]) {
    try {
      const cfv = JSON.parse(String(req.headers["cf-visitor"]));
      if (cfv?.scheme === "https" || cfv?.scheme === "http") proto = cfv.scheme;
    } catch {}
  }
  if (!proto) {
    const isLocal = /^(localhost|127\.0\.0\.1|\[::1\])(?::\d+)?$/i.test(host);
    proto = req.socket?.encrypted || !isLocal ? "https" : "http";
  }
  return `${proto}://${host}`;
}

function readAndroidManifest() {
  try {
    return JSON.parse(fs.readFileSync(path.join(ANDROID_DIR, "latest.json"), "utf8"));
  } catch {
    return null;
  }
}

function formatBytesMb(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n <= 0) return null;
  return `${(n / (1024 * 1024)).toFixed(1)} MB`;
}

function buildAndroidEmbedMeta(req, urlPath, manifest, fallbackApkStat) {
  const origin = requestPublicOrigin(req);
  const apks = manifest?.apks && typeof manifest.apks === "object" ? manifest.apks : {};
  const abi = apks["arm64-v8a"] ? "arm64-v8a" : Object.keys(apks)[0] || "arm64-v8a";
  const apk = apks[abi] || null;
  const rawTarget = apk?.url || manifest?.page || manifest?.url;
  const target = typeof rawTarget === "string" && rawTarget.trim() ? rawTarget.trim() : null;

  const version = typeof manifest?.version === "string" && manifest.version.trim() ? manifest.version.trim() : null;
  let buildNum = null;
  const nameMatch = typeof apk?.name === "string" ? /-b(\d+)-/i.exec(apk.name) : null;
  if (nameMatch) {
    buildNum = Number(nameMatch[1]);
  } else if (Number.isInteger(manifest?.version_code) && manifest.version_code > 0) {
    const rem = manifest.version_code % 1000;
    if (rem > 0) buildNum = rem;
  }
  const sizeStr = formatBytesMb(apk?.size || fallbackApkStat?.size);

  const authorParts = ["Official Android Build"];
  if (version) {
    authorParts.push(buildNum ? `v${version} (Build ${buildNum})` : `v${version}`);
  }
  if (sizeStr) authorParts.push(sizeStr);
  if (abi) authorParts.push(abi);

  const rawNotes = typeof manifest?.notes === "string" ? manifest.notes.replace(/\s+/g, " ").trim() : "";
  const notes = rawNotes.length > 180 ? `${rawNotes.slice(0, 179).trimEnd()}…` : rawNotes;

  const title = "Rustudio — Official APK Download";
  const description = notes
    ? `Direct download for the official signed Rustudio Android APK.\n\nLatest: ${notes}`
    : "Direct download for the official signed Rustudio Android APK — native Roblox Studio built in Rust for Android.";

  const canonicalUrl = `${origin}${urlPath === "/android" || urlPath === "/android/" ? "/android/latest.apk" : urlPath}`;
  const oembedUrl = `${origin}/android/oembed.json`;

  let imageUrl = `${origin}/rustudio-512.png`;
  let imageWidth = 512;
  let imageHeight = 512;
  let twitterCard = "summary";
  const ogFile = resolveStaticFile("android-og.png");
  if (ogFile) {
    try {
      const st = fs.statSync(ogFile);
      const rev = `${st.size.toString(16)}-${Math.floor(st.mtimeMs).toString(16)}`;
      imageUrl = `${origin}/android-og.png?v=${rev}`;
    } catch {
      imageUrl = `${origin}/android-og.png`;
    }
    imageWidth = 1200;
    imageHeight = 630;
    twitterCard = "summary_large_image";
  }

  return {
    origin,
    target,
    title,
    description,
    authorName: authorParts.join(" · "),
    canonicalUrl,
    oembedUrl,
    imageUrl,
    imageWidth,
    imageHeight,
    twitterCard,
  };
}

function sendAndroidEmbedHtml(req, res, urlPath, manifest, fallbackApkStat = null) {
  const m = buildAndroidEmbedMeta(req, urlPath, manifest, fallbackApkStat);
  const html = `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>${escapeHtmlAttr(m.title)}</title>
  <meta name="theme-color" content="#26BDFD" />
  <meta name="description" content="${escapeHtmlAttr(m.description)}" />
  <meta property="og:type" content="website" />
  <meta property="og:site_name" content="Rustudio" />
  <meta property="og:title" content="${escapeHtmlAttr(m.title)}" />
  <meta property="og:description" content="${escapeHtmlAttr(m.description)}" />
  <meta property="og:url" content="${escapeHtmlAttr(m.canonicalUrl)}" />
  <meta property="og:image" content="${escapeHtmlAttr(m.imageUrl)}" />
  <meta property="og:image:secure_url" content="${escapeHtmlAttr(m.imageUrl)}" />
  <meta property="og:image:type" content="image/png" />
  <meta property="og:image:width" content="${m.imageWidth}" />
  <meta property="og:image:height" content="${m.imageHeight}" />
  <meta property="og:image:alt" content="${escapeHtmlAttr(m.title)}" />
  <meta name="twitter:card" content="${m.twitterCard}" />
  <meta name="twitter:title" content="${escapeHtmlAttr(m.title)}" />
  <meta name="twitter:description" content="${escapeHtmlAttr(m.description)}" />
  <meta name="twitter:image" content="${escapeHtmlAttr(m.imageUrl)}" />
  <link rel="alternate" type="application/json+oembed" href="${escapeHtmlAttr(m.oembedUrl)}" title="${escapeHtmlAttr(m.title)}" />
</head>
<body>
  <p>${escapeHtmlAttr(m.title)}</p>
</body>
</html>
`;
  const payload = Buffer.from(html, "utf8");
  res.writeHead(200, {
    "Content-Type": "text/html; charset=utf-8",
    "Content-Length": payload.length,
    "Cache-Control": "no-cache, no-store, must-revalidate",
    Vary: "User-Agent",
  });
  res.end(req.method === "HEAD" ? undefined : payload);
}

function sendAndroidOembedJson(req, res, manifest) {
  const m = buildAndroidEmbedMeta(req, "/android/latest.apk", manifest, null);
  const payload = Buffer.from(
    JSON.stringify({
      version: "1.0",
      type: "link",
      provider_name: "Rustudio",
      provider_url: m.origin,
      author_name: m.authorName,
      author_url: `${m.origin}/android/latest.apk`,
    }),
    "utf8",
  );
  res.writeHead(200, {
    "Content-Type": "application/json; charset=utf-8",
    "Content-Length": payload.length,
    "Cache-Control": "no-cache, no-store, must-revalidate",
  });
  res.end(req.method === "HEAD" ? undefined : payload);
}

const GH_RELEASES_URL =
  process.env.RUSTUDIO_RELEASES_API ||
  "https://api.github.com/repos/rustudio-org/rustudio/releases?per_page=10";
const GH_CACHE_TTL_MS = 5 * 60 * 1000;
let ghReleasesCache = { fetchedAt: 0, releases: [], inflight: null };

function detectApkAbi(name) {
  const lower = String(name || "").toLowerCase();
  if (!lower.endsWith(".apk")) return null;
  if (lower.includes("arm64-v8a") || lower.includes("aarch64") || lower.includes("arm64")) return "arm64-v8a";
  if (lower.includes("armeabi-v7a") || lower.includes("armv7") || lower.includes("arm32")) return "armeabi-v7a";
  if (lower.includes("x86_64") || lower.includes("amd64")) return "x86_64";
  return null;
}

function summarizeReleaseNotes(body) {
  const lines = String(body || "")
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter((l) => l && !l.startsWith("#") && !l.startsWith("---"));
  const first = (lines[0] || "").replace(/\*\*([^*]+)\*\*/g, "$1").replace(/`([^`]+)`/g, "$1");
  return first.length > 260 ? `${first.slice(0, 259).trimEnd()}…` : first;
}

async function fetchSha256Sums(url) {
  const map = new Map();
  if (!url) return map;
  try {
    const resp = await fetch(url, {
      headers: { "User-Agent": "rustudio-web/1.0" },
      signal: AbortSignal.timeout(3500),
    });
    if (!resp.ok) return map;
    const text = await resp.text();
    for (const line of text.split(/\r?\n/)) {
      const m = /^([0-9a-f]{64})\s+\*?(.+)$/i.exec(line.trim());
      if (m) map.set(m[2].trim(), m[1].toLowerCase());
    }
  } catch {}
  return map;
}

async function refreshGithubReleases() {
  if (ghReleasesCache.inflight) return ghReleasesCache.inflight;
  ghReleasesCache.inflight = (async () => {
    try {
      const resp = await fetch(GH_RELEASES_URL, {
        headers: {
          Accept: "application/vnd.github+json",
          "User-Agent": "rustudio-web/1.0",
        },
        signal: AbortSignal.timeout(4000),
      });
      if (!resp.ok) return ghReleasesCache.releases;
      const raw = await resp.json();
      if (!Array.isArray(raw)) return ghReleasesCache.releases;

      const parsed = [];
      for (const rel of raw) {
        if (!rel || rel.draft) continue;
        const assets = Array.isArray(rel.assets) ? rel.assets : [];
        const android = {};
        let ios = null;
        let sumsAsset = null;
        for (const a of assets) {
          const name = String(a?.name || "");
          const dl = String(a?.browser_download_url || "");
          if (!name || !dl) continue;
          if (name === "SHA256SUMS") {
            sumsAsset = dl;
            continue;
          }
          const abi = detectApkAbi(name);
          if (abi) {
            android[abi] = { name, url: dl, size: Number(a.size) || 0, sha256: "" };
          } else if (name.toLowerCase().endsWith(".ipa")) {
            ios = { name, url: dl, size: Number(a.size) || 0, sha256: "" };
          }
        }
        if (!ios && Object.keys(android).length === 0) continue;
        const tag = String(rel.tag_name || "").trim();
        const version = tag.replace(/^v/i, "");
        parsed.push({
          version,
          label: tag || `v${version}`,
          prerelease: Boolean(rel.prerelease),
          published_at: rel.published_at || "",
          html_url: rel.html_url || "https://github.com/rustudio-org/rustudio/releases",
          notes: summarizeReleaseNotes(rel.body),
          android,
          ios,
          _sumsUrl: sumsAsset,
        });
      }

      // Populate SHA-256 checksums for the latest 3 mobile releases in parallel.
      await Promise.all(
        parsed.slice(0, 3).map(async (item) => {
          if (!item._sumsUrl) return;
          const sums = await fetchSha256Sums(item._sumsUrl);
          for (const apk of Object.values(item.android)) {
            if (sums.has(apk.name)) apk.sha256 = sums.get(apk.name);
          }
          if (item.ios && sums.has(item.ios.name)) {
            item.ios.sha256 = sums.get(item.ios.name);
          }
        }),
      );
      for (const item of parsed) delete item._sumsUrl;

      ghReleasesCache.releases = parsed;
      ghReleasesCache.fetchedAt = Date.now();
    } catch {}
    return ghReleasesCache.releases;
  })().finally(() => {
    ghReleasesCache.inflight = null;
  });
  return ghReleasesCache.inflight;
}

async function buildMobileCatalog() {
  const now = Date.now();
  let gh = ghReleasesCache.releases;
  if (gh.length === 0 && now - ghReleasesCache.fetchedAt > 15_000) {
    gh = await refreshGithubReleases();
  } else if (now - ghReleasesCache.fetchedAt > GH_CACHE_TTL_MS) {
    refreshGithubReleases().catch(() => {});
  }

  const releases = gh.map((r) => ({
    ...r,
    android: { ...r.android },
    ios: r.ios ? { ...r.ios } : null,
  }));

  const manifest = readAndroidManifest();
  if (manifest && typeof manifest.version === "string" && manifest.version.trim()) {
    const ver = manifest.version.trim().replace(/^v/i, "");
    const localApks = {};
    if (manifest.apks && typeof manifest.apks === "object") {
      for (const [abi, entry] of Object.entries(manifest.apks)) {
        if (entry && typeof entry.url === "string" && entry.url.trim()) {
          localApks[abi] = {
            name: entry.name || `rustudio-${ver}-${abi}.apk`,
            url: entry.url.trim(),
            size: Number(entry.size) || 0,
            sha256: typeof entry.sha256 === "string" ? entry.sha256 : "",
          };
        }
      }
    }
    const existingIdx = releases.findIndex((r) => r.version === ver);
    if (existingIdx >= 0) {
      const target = releases[existingIdx];
      target.android = { ...target.android, ...localApks };
      if (manifest.version_code) target.version_code = manifest.version_code;
      if (!target.notes && manifest.notes) target.notes = String(manifest.notes);
    } else if (Object.keys(localApks).length > 0) {
      releases.unshift({
        version: ver,
        label: `v${ver}`,
        version_code: manifest.version_code || null,
        prerelease: false,
        published_at: manifest.published_at || "",
        html_url: "https://github.com/rustudio-org/rustudio/releases",
        notes: typeof manifest.notes === "string" ? manifest.notes : "",
        android: localApks,
        ios: null,
      });
    }
  }

  return { generated_at: new Date().toISOString(), releases };
}

function readMobileTemplate() {
  for (const candidate of [
    path.join(ROOT, "web", "mobile.html"),
    path.join(ROOT, "scripts", "mobile.html"),
    path.join(DIST, "mobile.html"),
  ]) {
    try {
      if (fs.existsSync(candidate) && fs.statSync(candidate).isFile()) {
        return fs.readFileSync(candidate, "utf8");
      }
    } catch {}
  }
  return null;
}

async function sendMobilePage(req, res) {
  const tpl = readMobileTemplate();
  if (!tpl) {
    res.writeHead(404, { "Content-Type": "text/plain; charset=utf-8" });
    res.end("Mobile downloads page not installed");
    return;
  }
  const origin = requestPublicOrigin(req);
  const catalog = await buildMobileCatalog();
  const latest = catalog.releases[0];
  const verLabel = latest?.label || "Latest";
  const title = `Rustudio Mobile — ${verLabel} Downloads (Android & iOS)`;
  const description =
    "Download official signed Rustudio builds for Android (64-bit, 32-bit, x86_64) and iOS / iPadOS (.ipa).";

  let ogImage = `${origin}/rustudio-512.png`;
  let ogWidth = "512";
  let ogHeight = "512";
  let twitterCard = "summary";
  const ogFile = resolveStaticFile("android-og.png");
  if (ogFile) {
    try {
      const st = fs.statSync(ogFile);
      ogImage = `${origin}/android-og.png?v=${st.size.toString(16)}-${Math.floor(st.mtimeMs).toString(16)}`;
    } catch {
      ogImage = `${origin}/android-og.png`;
    }
    ogWidth = "1200";
    ogHeight = "630";
    twitterCard = "summary_large_image";
  }

  const safeJson = JSON.stringify(catalog).replace(/</g, "\\u003c").replace(/\u2028/g, "\\u2028").replace(/\u2029/g, "\\u2029");
  const html = tpl
    .replaceAll("__TITLE__", escapeHtmlAttr(title))
    .replaceAll("__DESCRIPTION__", escapeHtmlAttr(description))
    .replaceAll("__CANONICAL_URL__", escapeHtmlAttr(`${origin}/mobile`))
    .replaceAll("__OG_IMAGE__", escapeHtmlAttr(ogImage))
    .replaceAll("__OG_WIDTH__", ogWidth)
    .replaceAll("__OG_HEIGHT__", ogHeight)
    .replaceAll("__TWITTER_CARD__", twitterCard)
    .replace("__INITIAL_DATA__", safeJson);

  const payload = Buffer.from(html, "utf8");
  res.writeHead(200, {
    "Content-Type": "text/html; charset=utf-8",
    "Content-Length": payload.length,
    "Cache-Control": "no-cache, no-store, must-revalidate",
  });
  res.end(req.method === "HEAD" ? undefined : payload);
}

// Self-hosted installs keep the single-process default. On the VPS only
// rustudio-mcp owns the WebSockets and the persistent OAuth state.
const mcpRelay = process.env.MCP_EMBEDDED === "0"
  ? null
  : (await import("./mcp-relay.mjs")).createMcpRelay({ publicOrigin: process.env.MCP_PUBLIC_ORIGIN });
const rbxWsRelay = createRbxWsRelay();

function handle(req, res) {
  const rawUrl = req.url || "/";
  const urlPath = decodeURIComponent(rawUrl.split("?")[0]);
  if (
    urlPath === "/__mcp" ||
    urlPath.startsWith("/__mcp/") ||
    urlPath === "/__mcp_health" ||
    urlPath.startsWith("/__mcp_oauth/") ||
    urlPath.startsWith("/.well-known/oauth-") ||
    urlPath === "/.well-known/openid-configuration" ||
    urlPath.startsWith("/.well-known/openid-configuration/")
  ) {
    if (mcpRelay) mcpRelay.serveHttp(req, res);
    else res.writeHead(404).end();
    return;
  }
  if (urlPath === "/__health" || urlPath === "/__rbx_health") {
    res.writeHead(200, { "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store" });
    res.end("ok\n");
    return;
  }
  if ((req.method === "GET" || req.method === "HEAD") && urlPath === "/rbx-assets/index.json") {
    const idSet = new Set();
    for (const root of STUDIO_PACKS_DIRS) {
      const dir = path.join(root, "rbx-assets");
      try {
        for (const name of fs.readdirSync(dir)) {
          const m = /^(\d+)\.bin$/.exec(name);
          if (m) idSet.add(Number(m[1]));
        }
      } catch {}
    }
    const payload = Buffer.from(JSON.stringify([...idSet]));
    res.writeHead(200, {
      "Content-Type": "application/json; charset=utf-8",
      "Cache-Control": "no-cache",
      "Content-Length": payload.length,
    });
    res.end(req.method === "HEAD" ? undefined : payload);
    return;
  }
  if (rawUrl.startsWith("/__rbx/")) {
    handleRbxProxy(req, res, rawUrl);
    return;
  }
  if (
    req.method === "POST" &&
    (urlPath === "/__debug_report" || (urlPath === "/__debug_log" && isManualDebugReportRequest(req)))
  ) {
    if (!DEBUG_REPORTS_DIR) {
      req.resume();
      res.writeHead(204);
      res.end();
      return;
    }
    const clientIp =
      String(req.headers["cf-connecting-ip"] || req.headers["x-forwarded-for"] || req.socket.remoteAddress || "")
        .split(",")[0]
        .trim() || "unknown";
    if (!debugReportAllow(clientIp)) {
      req.resume();
      res.writeHead(429);
      res.end();
      return;
    }
    const contentLength = Number(req.headers["content-length"] || 0);
    if (Number.isFinite(contentLength) && contentLength > DEBUG_REPORT_MAX_BATCH_BYTES * 2) {
      req.resume();
      res.writeHead(413);
      res.end();
      return;
    }
    const chunks = [];
    let totalBytes = 0;
    req.on("data", (chunk) => {
      if (totalBytes < DEBUG_REPORT_MAX_BATCH_BYTES) {
        const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
        const take =
          buf.length <= DEBUG_REPORT_MAX_BATCH_BYTES - totalBytes
            ? buf
            : buf.subarray(0, DEBUG_REPORT_MAX_BATCH_BYTES - totalBytes);
        chunks.push(take);
        totalBytes += take.length;
      }
    });
    req.on("end", () => {
      try {
        const body = Buffer.concat(chunks).toString("utf8");
        const result = saveManualDebugReport(req, body);
        const headers = result.reportId ? { "X-Report-Id": result.reportId } : undefined;
        res.writeHead(204, headers);
        res.end();
      } catch (err) {
        console.error("[debug-report] failed to save manual report:", err?.message || err);
        res.writeHead(500);
        res.end();
      }
    });
    return;
  }
  if (req.method === "POST" && (urlPath === "/__diag" || urlPath === "/__debug_log")) {
    // Acknowledge older clients without buffering or logging their debug batches.
    if (urlPath === "/__debug_log" || !DIAG_LOG_PATH) {
      req.resume();
      res.writeHead(204);
      res.end();
      return;
    }
    const clientIp =
      String(req.headers["cf-connecting-ip"] || req.headers["x-forwarded-for"] || req.socket.remoteAddress || "")
        .split(",")[0]
        .trim() || "unknown";
    if (!diagAllow(clientIp)) {
      res.writeHead(429);
      res.end();
      return;
    }
    const maxBytes = DIAG_MAX_BYTES;
    const maxLines = DIAG_MAX_LINES;
    const chunks = [];
    let totalBytes = 0;
    req.on("data", (chunk) => {
      if (totalBytes < maxBytes) {
        const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
        const take = buf.length <= maxBytes - totalBytes ? buf : buf.subarray(0, maxBytes - totalBytes);
        chunks.push(take);
        totalBytes += take.length;
      }
    });
    req.on("end", () => {
      const body = Buffer.concat(chunks).toString("utf8");
      const clean = scrubSecrets(body.trim());
      if (clean) {
        const ts = new Date().toISOString();
        const out = clean
          .split(/\r?\n/)
          .filter(Boolean)
          .slice(0, maxLines)
          .map((l) => `[diag ${ts}] ${l.slice(0, 1500)}\n`)
          .join("");
        appendDiagLog(out);
      }
      res.writeHead(204);
      res.end();
    });
    return;
  }
  if (req.method !== "GET" && req.method !== "HEAD") {
    res.writeHead(405);
    res.end();
    return;
  }
  if (urlPath === "/mobile" || urlPath === "/mobile/") {
    sendMobilePage(req, res).catch((err) => {
      if (!res.headersSent) {
        res.writeHead(500, { "Content-Type": "text/plain; charset=utf-8" });
        res.end(`Error rendering mobile page: ${err?.message || err}`);
      }
    });
    return;
  }
  if (urlPath === "/mobile/releases.json") {
    buildMobileCatalog()
      .then((catalog) => {
        const payload = Buffer.from(JSON.stringify(catalog, null, 2), "utf8");
        res.writeHead(200, {
          "Content-Type": "application/json; charset=utf-8",
          "Content-Length": payload.length,
          "Cache-Control": "no-cache, no-store, must-revalidate",
        });
        res.end(req.method === "HEAD" ? undefined : payload);
      })
      .catch((err) => {
        if (!res.headersSent) {
          res.writeHead(500, { "Content-Type": "text/plain; charset=utf-8" });
          res.end(`Error building mobile catalog: ${err?.message || err}`);
        }
      });
    return;
  }
  if (urlPath === "/ios" || urlPath === "/ios/" || urlPath === "/ios/latest.ipa") {
    buildMobileCatalog()
      .then((catalog) => {
        const hit = catalog.releases.find((r) => r.ios && r.ios.url);
        if (hit?.ios?.url) {
          res.writeHead(302, {
            Location: hit.ios.url,
            "Cache-Control": "no-cache, no-store, must-revalidate",
          });
          res.end();
        } else {
          res.writeHead(302, {
            Location: "/mobile",
            "Cache-Control": "no-cache, no-store, must-revalidate",
          });
          res.end();
        }
      })
      .catch(() => {
        if (!res.headersSent) {
          res.writeHead(302, { Location: "/mobile" });
          res.end();
        }
      });
    return;
  }
  if (urlPath === "/android/oembed.json") {
    sendAndroidOembedJson(req, res, readAndroidManifest());
    return;
  }
  if (
    urlPath === "/android" ||
    urlPath === "/android/" ||
    urlPath === "/android/latest.apk" ||
    urlPath === "/android/latest-arm32.apk" ||
    urlPath === "/android/latest-x86_64.apk"
  ) {
    const manifest = readAndroidManifest();
    const wantedAbi =
      urlPath === "/android/latest-arm32.apk"
        ? "armeabi-v7a"
        : urlPath === "/android/latest-x86_64.apk"
          ? "x86_64"
          : "arm64-v8a";
    const rawTarget =
      manifest?.apks?.[wantedAbi]?.url ||
      (wantedAbi === "arm64-v8a"
        ? (manifest?.apks && typeof manifest.apks === "object" ? Object.values(manifest.apks)[0]?.url : null) ||
          manifest?.page ||
          manifest?.url
        : null);
    const target = typeof rawTarget === "string" && rawTarget.trim() ? rawTarget.trim() : null;
    if (isLinkPreviewBot(req)) {
      sendAndroidEmbedHtml(req, res, urlPath, manifest);
      return;
    }
    if (target) {
      res.writeHead(302, {
        Location: target,
        "Cache-Control": "no-cache, no-store, must-revalidate",
        Vary: "User-Agent",
      });
      res.end();
      return;
    }
    res.writeHead(404, { "Content-Type": "text/plain; charset=utf-8" });
    res.end("No Android APK published yet");
    return;
  }
  const rel = urlPath === "/" ? "index.html" : urlPath.replace(/^\/+/, "");
  const full = resolveStaticFile(rel);
  if (!full) {
    res.writeHead(404);
    res.end("Not found");
    return;
  }

  const ext = path.extname(full).toLowerCase();
  if (ext === ".apk" && urlPath.startsWith("/android/") && isLinkPreviewBot(req)) {
    let apkStat = null;
    try {
      apkStat = fs.statSync(full);
    } catch {}
    sendAndroidEmbedHtml(req, res, urlPath, readAndroidManifest(), apkStat);
    return;
  }
  const contentType = MIME[ext] || "application/octet-stream";
  const ae = String(req.headers["accept-encoding"] || "");

  let servePath = full;
  let encoding = null;
  if (ext !== ".gz" && ext !== ".png" && ext !== ".jpg" && ext !== ".apk") {
    if (ae.includes("br") && fs.existsSync(full + ".br")) {
      servePath = full + ".br";
      encoding = "br";
    } else if (ae.includes("gzip") && fs.existsSync(full + ".gz")) {
      servePath = full + ".gz";
      encoding = "gzip";
    }
  }

  const stat = fs.statSync(servePath);
  const etag = `"${stat.size.toString(16)}-${Math.floor(stat.mtimeMs).toString(16)}"`;
  if (req.headers["if-none-match"] === etag) {
    res.writeHead(304, { ETag: etag, "Cache-Control": cacheHeader(urlPath) });
    res.end();
    return;
  }

  const headers = {
    "Content-Type": contentType,
    "Content-Length": stat.size,
    "Cache-Control": cacheHeader(urlPath),
    ETag: etag,
    Vary: ext === ".apk" ? "Accept-Encoding, User-Agent" : "Accept-Encoding",
  };
  if (encoding) {
    headers["Content-Encoding"] = encoding;
    headers["X-Uncompressed-Length"] = fs.statSync(full).size;
  }

  res.writeHead(200, headers);
  if (req.method === "HEAD") {
    res.end();
    return;
  }
  fs.createReadStream(servePath).pipe(res);
}

const servers = [];
for (const host of HOSTS) {
  const srv = http.createServer(handle);
  srv.on("connection", (socket) => socket.on("error", () => socket.destroy()));
  attachUdpRelay(srv, {
    onLog: (msg) => {
      const line = `[relay ${new Date().toISOString()}] ${msg}\n`;
      process.stdout.write(line);
      appendDiagLog(line);
    },
  });
  srv.on("upgrade", (req, socket, head) => {
    if (rbxWsRelay.handleUpgrade(req, socket, head)) return;
    if (mcpRelay?.handleUpgrade(req, socket, head)) return;
    // The Team Create listener handles its own upgrades.
    if ((req.url || "").split("?")[0] !== "/__tc_udp") socket.destroy();
  });
  srv.listen(PORT, host, () => {
    console.log(`[rustudio-web] serving ${DIST} on http://${host}:${PORT} (br/gzip + immutable cache + /__tc_udp${mcpRelay ? " + /__mcp" : ""} + /__rbx_ws relay${DEBUG_REPORTS_DIR ? ` + /__debug_report -> ${DEBUG_REPORTS_DIR}` : ""})`);
  });
  servers.push(srv);
}

let shuttingDown = false;
function shutdown(signal) {
  if (shuttingDown) return;
  shuttingDown = true;
  console.log(`[rustudio-web] received ${signal}, shutting down...`);
  try {
    mcpRelay?.close();
  } catch (err) {
    console.error("[rustudio-web] mcpRelay.close failed:", err);
  }
  let remaining = servers.length;
  if (remaining === 0) process.exit(0);
  const forceExit = setTimeout(() => process.exit(0), 2000);
  if (typeof forceExit.unref === "function") forceExit.unref();
  for (const s of servers) {
    try {
      s.close(() => {
        remaining -= 1;
        if (remaining <= 0) process.exit(0);
      });
    } catch {
      remaining -= 1;
      if (remaining <= 0) process.exit(0);
    }
  }
}
process.on("SIGTERM", () => shutdown("SIGTERM"));
process.on("SIGINT", () => shutdown("SIGINT"));
