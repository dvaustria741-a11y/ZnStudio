#!/usr/bin/env node
/**
 * Minimal dumb WebSocket <-> UDP datagram relay for Rustudio Web Team Create (Option B).
 *
 * The browser (WASM) runs RUPP + QUIC v1 + patched TLS 1.3 (0xff00, ALPN rbx-rtcio)
 * + Roblox's replicator end-to-end. This relay NEVER parses, terminates, or decrypts
 * QUIC or RUPP traffic — it only forwards raw binary datagrams between one WebSocket
 * client and one validated Roblox UDMUX UDP endpoint.
 *
 * Standalone usage:
 *   node scripts/tc-udp-relay.mjs [--port 8089] [--allow-loopback]
 *
 * WebSocket URL:
 *   ws://127.0.0.1:8089/__tc_udp?host=128.116.63.33&port=64852
 */
import http from "node:http";
import crypto from "node:crypto";
import dgram from "node:dgram";
import path from "node:path";
import { fileURLToPath } from "node:url";

const WS_MAGIC = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_DGRAM_BYTES = 2048;
const IDLE_TIMEOUT_MS = 180_000;
const PING_INTERVAL_MS = 25_000;

function parseAllowedOrigins(raw) {
  if (!raw) return null;
  const list = Array.isArray(raw)
    ? raw.map((s) => String(s).trim()).filter(Boolean)
    : String(raw)
        .split(",")
        .map((s) => s.trim())
        .filter(Boolean);
  return list.length > 0 ? new Set(list) : null;
}

function isLoopbackAddr(addr) {
  return addr === "127.0.0.1" || addr === "::1" || addr === "::ffff:127.0.0.1";
}

function getClientIp(req) {
  const remote = req.socket?.remoteAddress || "unknown";
  const cfIp = req.headers["cf-connecting-ip"];
  if (typeof cfIp === "string" && cfIp.trim() && isLoopbackAddr(remote)) {
    return cfIp.split(",")[0].trim();
  }
  return remote;
}

/** Parse dotted-quad IPv4 into four octets, or null if invalid. */
export function parseIpv4(host) {
  if (typeof host !== "string") return null;
  const parts = host.split(".");
  if (parts.length !== 4) return null;
  const octets = [];
  for (const p of parts) {
    if (!/^(0|[1-9]\d{0,2})$/.test(p)) return null;
    const n = Number(p);
    if (n < 0 || n > 255) return null;
    octets.push(n);
  }
  return octets;
}

/** Validate that (host, port) is an allowed Roblox UDMUX UDP target. */
export function validateUdpTarget(host, portStr, opts = {}) {
  const octets = parseIpv4(host);
  if (!octets) return { ok: false, reason: "invalid IPv4 host" };
  const port = Number(portStr);
  if (!Number.isInteger(port) || port < 1 || port > 65535) {
    return { ok: false, reason: "invalid UDP port" };
  }

  const [a, b] = octets;
  const isLoopback = a === 127;
  if (isLoopback) {
    if (opts.allowLoopback) {
      return { ok: true, host, port };
    }
    return { ok: false, reason: "loopback targets disabled" };
  }

  if (port < 1024) {
    return { ok: false, reason: "privileged UDP port disallowed" };
  }

  // Block non-public IPv4 ranges unconditionally.
  const isPrivateOrSpecial =
    a === 0 ||
    a === 10 ||
    (a === 100 && b >= 64 && b <= 127) ||
    (a === 169 && b === 254) ||
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168) ||
    a >= 224;
  if (isPrivateOrSpecial) {
    return { ok: false, reason: "non-public IPv4 target disallowed" };
  }

  // Default policy: Roblox AS22697 UDMUX block (128.116.0.0/16), unless
  // TC_RELAY_ALLOW_ANY_PUBLIC=1 / opts.allowAnyPublic is explicitly set.
  const isRobloxUdmux = a === 128 && b === 116;
  if (!isRobloxUdmux && !opts.allowAnyPublic) {
    return { ok: false, reason: "host outside Roblox UDMUX 128.116.0.0/16 range" };
  }
  return { ok: true, host, port };
}

/** Encode a single unmasked RFC 6455 server->client frame. */
function encodeWsFrame(opcode, payload) {
  const len = payload.length;
  let header;
  if (len < 126) {
    header = Buffer.alloc(2);
    header[0] = 0x80 | (opcode & 0x0f);
    header[1] = len;
  } else if (len <= 0xffff) {
    header = Buffer.alloc(4);
    header[0] = 0x80 | (opcode & 0x0f);
    header[1] = 126;
    header.writeUInt16BE(len, 2);
  } else {
    header = Buffer.alloc(10);
    header[0] = 0x80 | (opcode & 0x0f);
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(len), 2);
  }
  return Buffer.concat([header, payload]);
}

function rejectUpgrade(socket, status, reasonText, body = reasonText) {
  const reason = status === 429 ? "Too Many Requests" : status === 403 ? "Forbidden" : "Bad Request";
  socket.end(
    `HTTP/1.1 ${status} ${reason}\r\nConnection: close\r\nContent-Type: text/plain\r\nContent-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`,
  );
}

/**
 * Attach the `/__tc_udp` WebSocket<->UDP relay handler to an existing Node HTTP server.
 * When `acceptRoot` is true, also accepts upgrades at `/` (for standalone mode).
 */
export function attachUdpRelay(server, opts = {}) {
  const allowLoopback = Boolean(opts.allowLoopback || process.env.TC_RELAY_ALLOW_LOOPBACK === "1");
  const allowAnyPublic = Boolean(opts.allowAnyPublic || process.env.TC_RELAY_ALLOW_ANY_PUBLIC === "1");
  const acceptRoot = Boolean(opts.acceptRoot);
  const allowedOrigins = parseAllowedOrigins(opts.allowedOrigins ?? process.env.TC_RELAY_ALLOWED_ORIGINS);
  const maxPerIp = Math.max(0, Number(opts.maxPerIp ?? process.env.TC_RELAY_MAX_PER_IP ?? 0) || 0);
  const maxConns = Math.max(0, Number(opts.maxConns ?? process.env.TC_RELAY_MAX_CONNS ?? 0) || 0);
  const idleTimeoutMs = Math.max(
    100,
    Number(opts.idleTimeoutMs ?? process.env.TC_RELAY_IDLE_TIMEOUT_MS ?? IDLE_TIMEOUT_MS) ||
      IDLE_TIMEOUT_MS,
  );
  const rawPing = opts.pingIntervalMs ?? process.env.TC_RELAY_PING_INTERVAL_MS;
  const pingIntervalMs =
    rawPing === undefined || rawPing === ""
      ? PING_INTERVAL_MS
      : Math.max(0, Number(rawPing) || 0);

  const logFn =
    typeof opts.onLog === "function"
      ? opts.onLog
      : opts.quiet || process.env.TC_RELAY_QUIET === "1"
        ? null
        : (line) => console.log(line);
  const log = (msg) => {
    if (!logFn) return;
    try {
      logFn(`[tc-udp-relay] ${msg}`);
    } catch {}
  };

  let totalConns = 0;
  let nextConnId = 0;
  const connsByIp = new Map();

  server.on("upgrade", (req, socket, head) => {
    const url = new URL(req.url || "/", "http://localhost");
    if (url.pathname !== "/__tc_udp" && !(acceptRoot && url.pathname === "/")) {
      return;
    }

    const clientIp = getClientIp(req);
    const upgrade = String(req.headers.upgrade || "").toLowerCase();
    const key = req.headers["sec-websocket-key"];
    if (upgrade !== "websocket" || typeof key !== "string" || !key) {
      log(`reject 400 client=${clientIp} reason="bad websocket upgrade"`);
      return rejectUpgrade(socket, 400, "Bad WebSocket Upgrade");
    }

    if (allowedOrigins) {
      const origin = typeof req.headers.origin === "string" ? req.headers.origin.trim() : "";
      if (!origin || !allowedOrigins.has(origin)) {
        log(`reject 403 client=${clientIp} reason="origin not allowed" origin=${origin || "none"}`);
        return rejectUpgrade(socket, 403, "Forbidden: origin not allowed");
      }
    }

    const check = validateUdpTarget(url.searchParams.get("host"), url.searchParams.get("port"), {
      allowLoopback,
      allowAnyPublic,
    });
    if (!check.ok) {
      log(`reject 403 client=${clientIp} reason="${check.reason}"`);
      return rejectUpgrade(socket, 403, `Forbidden: ${check.reason}`);
    }

    const curIpConns = connsByIp.get(clientIp) || 0;
    if (maxConns > 0 && totalConns >= maxConns) {
      log(`reject 429 client=${clientIp} reason="global cap (${totalConns}/${maxConns})"`);
      return rejectUpgrade(socket, 429, "Too Many Requests: global relay limit reached");
    }
    if (maxPerIp > 0 && curIpConns >= maxPerIp) {
      log(`reject 429 client=${clientIp} reason="per-ip cap (${curIpConns}/${maxPerIp})"`);
      return rejectUpgrade(socket, 429, "Too Many Requests: per-IP relay limit reached");
    }

    totalConns += 1;
    connsByIp.set(clientIp, curIpConns + 1);
    const connId = ++nextConnId;

    const accept = crypto.createHash("sha1").update(key + WS_MAGIC).digest("base64");
    socket.setNoDelay(true);
    socket.setKeepAlive?.(true, 30_000);
    socket.write(
      "HTTP/1.1 101 Switching Protocols\r\n" +
        "Upgrade: websocket\r\n" +
        "Connection: Upgrade\r\n" +
        `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
    );

    const { host, port } = check;
    const udp = dgram.createSocket("udp4");
    const startedAt = Date.now();
    let txPkts = 0;
    let txBytes = 0;
    let rxPkts = 0;
    let rxBytes = 0;
    let lastTxAt = 0;
    let lastRxAt = 0;
    let closed = false;
    let rxBuf = Buffer.alloc(0);
    let fragOpcode = 0;
    let fragChunks = [];

    log(`#${connId} open client=${clientIp} target=${host}:${port} active=${totalConns}`);

    let idleTimer = setTimeout(() => cleanup("idle timeout"), idleTimeoutMs);
    idleTimer.unref?.();
    function bumpIdle() {
      clearTimeout(idleTimer);
      idleTimer = setTimeout(() => cleanup("idle timeout"), idleTimeoutMs);
      idleTimer.unref?.();
    }

    let pingTimer = null;
    if (pingIntervalMs > 0) {
      pingTimer = setInterval(() => {
        if (closed || socket.destroyed || !socket.writable) return;
        try {
          socket.write(encodeWsFrame(0x9, Buffer.alloc(0)));
        } catch (err) {
          cleanup(`ws ping error: ${err?.code || err?.message || "write failed"}`);
        }
      }, pingIntervalMs);
      pingTimer.unref?.();
    }

    function cleanup(reason = "closed") {
      if (closed) return;
      closed = true;
      clearTimeout(idleTimer);
      if (pingTimer) clearInterval(pingTimer);
      totalConns = Math.max(0, totalConns - 1);
      const next = (connsByIp.get(clientIp) || 1) - 1;
      if (next <= 0) connsByIp.delete(clientIp);
      else connsByIp.set(clientIp, next);
      const now = Date.now();
      const durSec = ((now - startedAt) / 1000).toFixed(1);
      const fmtAgo = (t) => (t ? `${((now - t) / 1000).toFixed(1)}s` : "never");
      log(
        `#${connId} close target=${host}:${port} reason="${reason}" dur=${durSec}s ` +
          `tx=${txPkts}pkt/${txBytes}B rx=${rxPkts}pkt/${rxBytes}B ` +
          `lastTx=${fmtAgo(lastTxAt)} lastRx=${fmtAgo(lastRxAt)} active=${totalConns}`,
      );
      try { udp.close(); } catch {}
      try { socket.end(); } catch {}
    }

    udp.on("message", (msg, rinfo) => {
      if (closed) return;
      if (rinfo.address !== host || rinfo.port !== port) return;
      if (msg.length > MAX_DGRAM_BYTES) return;
      rxPkts += 1;
      rxBytes += msg.length;
      lastRxAt = Date.now();
      bumpIdle();
      socket.write(encodeWsFrame(0x2, msg));
    });
    udp.on("error", (err) => cleanup(`udp error: ${err?.code || err?.message || "unknown"}`));
    udp.bind(0);

    function handleChunk(chunk) {
      if (closed || !chunk.length) return;
      rxBuf = rxBuf.length ? Buffer.concat([rxBuf, chunk]) : chunk;
      while (rxBuf.length >= 2) {
        const b0 = rxBuf[0];
        const b1 = rxBuf[1];
        const fin = (b0 & 0x80) !== 0;
        const opcode = b0 & 0x0f;
        const masked = (b1 & 0x80) !== 0;
        let len = b1 & 0x7f;
        let offset = 2;
        if (len === 126) {
          if (rxBuf.length < 4) return;
          len = rxBuf.readUInt16BE(2);
          offset = 4;
        } else if (len === 127) {
          if (rxBuf.length < 10) return;
          len = Number(rxBuf.readBigUInt64BE(2));
          offset = 10;
        }
        if (len > MAX_DGRAM_BYTES * 4) {
          cleanup(`ws frame too large (${len}B)`);
          return;
        }
        const need = offset + (masked ? 4 : 0) + len;
        if (rxBuf.length < need) return;

        let payload = Buffer.from(rxBuf.subarray(offset + (masked ? 4 : 0), need));
        if (masked) {
          const mask = rxBuf.subarray(offset, offset + 4);
          for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i & 3];
        }
        rxBuf = rxBuf.subarray(need);

        if (opcode === 0x8) {
          // Close
          let detail = "ws close frame";
          if (payload.length >= 2) {
            const code = payload.readUInt16BE(0);
            const text = payload.subarray(2).toString("utf8").replace(/[\r\n"]/g, " ").trim().slice(0, 120);
            detail = text ? `ws close code=${code} ${text}` : `ws close code=${code}`;
          }
          socket.write(encodeWsFrame(0x8, Buffer.alloc(0)));
          cleanup(detail);
          return;
        } else if (opcode === 0x9) {
          // Ping -> Pong
          bumpIdle();
          socket.write(encodeWsFrame(0xa, payload));
        } else if (opcode === 0xa) {
          bumpIdle();
        } else if (opcode === 0x2 || opcode === 0x0) {
          if (opcode === 0x2) {
            fragOpcode = 0x2;
            fragChunks = [payload];
          } else if (fragOpcode === 0x2) {
            fragChunks.push(payload);
          }
          if (fin && fragOpcode === 0x2) {
            const dgramBuf = fragChunks.length === 1 ? fragChunks[0] : Buffer.concat(fragChunks);
            fragOpcode = 0;
            fragChunks = [];
            if (dgramBuf.length > 0 && dgramBuf.length <= MAX_DGRAM_BYTES) {
              txPkts += 1;
              txBytes += dgramBuf.length;
              lastTxAt = Date.now();
              bumpIdle();
              udp.send(dgramBuf, port, host);
            }
          }
        }
      }
    }

    socket.on("data", handleChunk);
    socket.on("end", () => cleanup("ws socket end"));
    socket.on("close", (hadError) => cleanup(hadError ? "ws socket close (hadError)" : "ws socket close"));
    socket.on("error", (err) => cleanup(`ws socket error: ${err?.code || err?.message || "unknown"}`));
    if (head && head.length) handleChunk(head);
  });
}

// Standalone CLI entry point
const isMain =
  process.argv[1] &&
  path.resolve(fileURLToPath(import.meta.url)).toLowerCase() === path.resolve(process.argv[1]).toLowerCase();
if (isMain) {
  const args = process.argv.slice(2);
  let port = Number(process.env.TC_RELAY_PORT || 8089);
  let host = process.env.TC_RELAY_HOST || "127.0.0.1";
  let allowLoopback = process.env.TC_RELAY_ALLOW_LOOPBACK === "1";
  let allowAnyPublic = process.env.TC_RELAY_ALLOW_ANY_PUBLIC === "1";
  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--port" && args[i + 1]) port = Number(args[++i]);
    else if (args[i] === "--host" && args[i + 1]) host = args[++i];
    else if (args[i] === "--allow-loopback") allowLoopback = true;
    else if (args[i] === "--allow-any-public") allowAnyPublic = true;
  }

  const srv = http.createServer((_req, res) => {
    res.writeHead(200, { "Content-Type": "text/plain" });
    res.end("Rustudio Team Create dumb WS<->UDP relay\n");
  });
  attachUdpRelay(srv, { allowLoopback, allowAnyPublic, acceptRoot: true });
  srv.listen(port, host, () => {
    console.log(
      `[tc-udp-relay] listening on ws://${host}:${port}/__tc_udp` +
        (allowLoopback ? " (loopback allowed)" : "") +
        (allowAnyPublic ? " (any public IPv4 allowed)" : " (128.116.0.0/16)"),
    );
  });
}
