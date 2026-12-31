#!/usr/bin/env node
/**
 * Authenticated Roblox Realtime WebSocket relay (`/__rbx_ws/<host>/<path>?<query>`).
 *
 * Browsers cannot attach `Cookie: .ROBLOSECURITY=...` or custom `User-Agent`
 * headers to cross-origin `WebSocket` upgrades. This zero-dependency Node relay:
 *   1. Accepts a same-origin WebSocket upgrade at `/__rbx_ws/<host>/<path>?<query>`
 *      (strictly restricted to `realtime*.roblox.com`).
 *   2. Reads a single initial JSON auth frame from the browser:
 *        `{ "__rsw_auth": true, "cookie": "...", "userAgent": "RobloxStudio/WinInet ..." }`
 *      so credentials never appear in URLs or server logs.
 *   3. Opens a TLS RFC 6455 WebSocket connection upstream to `wss://<host><path><query>`
 *      with the Cookie & User-Agent headers, notifies the browser with
 *      `{"__rsw_ready":true}`, and transparently proxies all subsequent frames.
 */
import crypto from "node:crypto";
import tls from "node:tls";

const WS_MAGIC = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const REALTIME_HOST_RE = /^realtime[a-z0-9-]*\.roblox\.com$/i;
const MAX_FRAME_BYTES = 4 * 1024 * 1024;
const AUTH_TIMEOUT_MS = 10_000;
const UPSTREAM_HANDSHAKE_TIMEOUT_MS = 15_000;

function encodeWsFrame(opcode, payload, mask = false, fin = true) {
  const buf = Buffer.isBuffer(payload) ? payload : Buffer.from(payload || "");
  const len = buf.length;
  let headerLen = 2;
  if (len >= 126 && len <= 65535) headerLen += 2;
  else if (len > 65535) headerLen += 8;
  if (mask) headerLen += 4;

  const out = Buffer.allocUnsafe(headerLen + len);
  out[0] = (fin ? 0x80 : 0x00) | (opcode & 0x0f);
  const maskBit = mask ? 0x80 : 0x00;
  let offset = 2;
  if (len < 126) {
    out[1] = maskBit | len;
  } else if (len <= 65535) {
    out[1] = maskBit | 126;
    out.writeUInt16BE(len, 2);
    offset = 4;
  } else {
    out[1] = maskBit | 127;
    out.writeBigUInt64BE(BigInt(len), 2);
    offset = 10;
  }

  if (mask) {
    const maskKey = crypto.randomBytes(4);
    maskKey.copy(out, offset);
    offset += 4;
    for (let i = 0; i < len; i++) {
      out[offset + i] = buf[i] ^ maskKey[i & 3];
    }
  } else {
    buf.copy(out, offset);
  }
  return out;
}

/**
 * Incremental RFC 6455 frame parser that yields `{ fin, opcode, payload }` objects.
 */
function createWsParser(expectMasked, onFrame, onError) {
  let buf = Buffer.alloc(0);
  return function push(chunk) {
    if (!chunk || chunk.length === 0) return;
    buf = buf.length === 0 ? Buffer.from(chunk) : Buffer.concat([buf, chunk]);
    while (buf.length >= 2) {
      const b0 = buf[0];
      const b1 = buf[1];
      const fin = (b0 & 0x80) !== 0;
      const opcode = b0 & 0x0f;
      const masked = (b1 & 0x80) !== 0;
      if (expectMasked && !masked) {
        onError(new Error("Expected masked WebSocket frame from client"));
        return;
      }
      let len = b1 & 0x7f;
      let offset = 2;
      if (len === 126) {
        if (buf.length < 4) return;
        len = buf.readUInt16BE(2);
        offset = 4;
      } else if (len === 127) {
        if (buf.length < 10) return;
        const big = buf.readBigUInt64BE(2);
        if (big > BigInt(MAX_FRAME_BYTES)) {
          onError(new Error("WebSocket frame exceeds limit"));
          return;
        }
        len = Number(big);
        offset = 10;
      }
      if (len > MAX_FRAME_BYTES) {
        onError(new Error("WebSocket frame exceeds limit"));
        return;
      }
      const total = offset + (masked ? 4 : 0) + len;
      if (buf.length < total) return;

      let payload;
      if (masked) {
        const maskKey = buf.subarray(offset, offset + 4);
        offset += 4;
        payload = Buffer.allocUnsafe(len);
        for (let i = 0; i < len; i++) {
          payload[i] = buf[offset + i] ^ maskKey[i & 3];
        }
      } else {
        payload = Buffer.from(buf.subarray(offset, offset + len));
      }
      buf = buf.subarray(total);
      onFrame({ fin, opcode, payload });
    }
  };
}

function rejectUpgrade(socket, status, reason, body = reason) {
  socket.on("error", () => socket.destroy());
  socket.end(
    `HTTP/1.1 ${status} ${reason}\r\nConnection: close\r\nContent-Type: text/plain\r\nContent-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`,
  );
}

function sanitizeUa(raw) {
  const cleaned = String(raw || "")
    .replace(/[\r\n]+/g, " ")
    .trim()
    .slice(0, 180);
  if (cleaned.startsWith("RobloxStudio/WinInet") || cleaned.startsWith("Roblox/WinInet")) {
    return cleaned;
  }
  return "RobloxStudio/WinInet";
}

function sendClientClose(socket, code, reason = "") {
  if (!socket || socket.destroyed) return;
  try {
    const reasonBuf = Buffer.from(String(reason).slice(0, 100), "utf8");
    const payload = Buffer.allocUnsafe(2 + reasonBuf.length);
    payload.writeUInt16BE(code, 0);
    reasonBuf.copy(payload, 2);
    socket.write(encodeWsFrame(0x8, payload, false, true));
  } catch {}
  try {
    socket.end();
  } catch {}
}

/**
 * Creates a `/__rbx_ws/` WebSocket relay handler.
 */
export function createRbxWsRelay() {
  function handleUpgrade(req, socket, head) {
    const rawUrl = req.url || "/";
    if (!rawUrl.startsWith("/__rbx_ws/")) {
      return false;
    }

    const upgrade = String(req.headers.upgrade || "").toLowerCase();
    const key = req.headers["sec-websocket-key"];
    if (upgrade !== "websocket" || typeof key !== "string" || !key) {
      rejectUpgrade(socket, 400, "Bad Request", "Expected WebSocket upgrade");
      return true;
    }

    const rest = rawUrl.slice("/__rbx_ws/".length);
    const slash = rest.indexOf("/");
    const host = (slash === -1 ? rest : rest.slice(0, slash)).toLowerCase();
    const pathAndQuery = slash === -1 ? "/" : rest.slice(slash);
    if (!REALTIME_HOST_RE.test(host) || /[\r\n]/.test(pathAndQuery)) {
      rejectUpgrade(socket, 403, "Forbidden", "Disallowed WebSocket relay host");
      return true;
    }

    const accept = crypto.createHash("sha1").update(key + WS_MAGIC).digest("base64");
    socket.write(
      `HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`,
    );
    socket.setNoDelay(true);

    let closed = false;
    let authed = false;
    let upstreamReady = false;
    let upstreamSocket = null;
    const queuedFrames = [];

    function cleanup(closeCode = 1000, reason = "") {
      if (closed) return;
      closed = true;
      clearTimeout(authTimer);
      if (upstreamSocket && !upstreamSocket.destroyed) {
        try {
          upstreamSocket.destroy();
        } catch {}
      }
      sendClientClose(socket, closeCode, reason);
    }

    const authTimer = setTimeout(() => {
      if (!authed && !closed) {
        cleanup(4001, "Auth frame timeout");
      }
    }, AUTH_TIMEOUT_MS);

    function connectUpstream(cookie, userAgent) {
      const wsKey = crypto.randomBytes(16).toString("base64");
      const expectedAccept = crypto.createHash("sha1").update(wsKey + WS_MAGIC).digest("base64");
      const ua = sanitizeUa(userAgent);
      const cleanCookie = String(cookie || "").replace(/[\r\n]+/g, "").trim();

      const up = tls.connect({
        host,
        port: 443,
        servername: host,
      });
      upstreamSocket = up;
      up.setNoDelay(true);

      const hsTimer = setTimeout(() => {
        if (!upstreamReady && !closed) {
          cleanup(1011, "Upstream handshake timeout");
        }
      }, UPSTREAM_HANDSHAKE_TIMEOUT_MS);

      let hsBuf = Buffer.alloc(0);
      const upstreamParser = createWsParser(
        false,
        ({ fin, opcode, payload }) => {
          if (closed) return;
          if (opcode === 0x8) {
            // Close from Roblox upstream -> mirror to browser.
            try {
              socket.write(encodeWsFrame(0x8, payload, false, true));
            } catch {}
            cleanup(1000, "Upstream closed");
            return;
          }
          if (opcode === 0x9) {
            // Ping from upstream -> reply with masked pong immediately.
            try {
              up.write(encodeWsFrame(0xa, payload, true, true));
            } catch {}
            return;
          }
          if (opcode === 0xa) {
            return;
          }
          try {
            socket.write(encodeWsFrame(opcode, payload, false, fin));
          } catch {
            cleanup(1011, "Client write failed");
          }
        },
        () => cleanup(1002, "Upstream protocol error"),
      );

      up.on("secureConnect", () => {
        if (closed) return;
        const lines = [
          `GET ${pathAndQuery} HTTP/1.1`,
          `Host: ${host}`,
          "Upgrade: websocket",
          "Connection: Upgrade",
          `Sec-WebSocket-Key: ${wsKey}`,
          "Sec-WebSocket-Version: 13",
          `User-Agent: ${ua}`,
        ];
        if (cleanCookie) {
          lines.push(`Cookie: .ROBLOSECURITY=${cleanCookie}`);
        }
        lines.push("", "");
        up.write(lines.join("\r\n"));
      });

      up.on("data", (chunk) => {
        if (closed) return;
        if (!upstreamReady) {
          hsBuf = hsBuf.length === 0 ? Buffer.from(chunk) : Buffer.concat([hsBuf, chunk]);
          const sep = hsBuf.indexOf("\r\n\r\n");
          if (sep === -1) {
            if (hsBuf.length > 32768) {
              clearTimeout(hsTimer);
              cleanup(1011, "Upstream handshake too large");
            }
            return;
          }
          clearTimeout(hsTimer);
          const headerText = hsBuf.subarray(0, sep).toString("latin1");
          const remainder = hsBuf.subarray(sep + 4);
          hsBuf = Buffer.alloc(0);

          const statusLine = headerText.split("\r\n")[0] || "";
          if (!/^HTTP\/1\.[01]\s+101\b/.test(statusLine)) {
            cleanup(1011, `Upstream rejected upgrade: ${statusLine.slice(0, 60)}`);
            return;
          }
          const acceptMatch = /\r\nsec-websocket-accept:\s*([^\r\n]+)/i.exec(headerText);
          if (!acceptMatch || acceptMatch[1].trim() !== expectedAccept) {
            cleanup(1002, "Upstream Sec-WebSocket-Accept mismatch");
            return;
          }

          upstreamReady = true;
          try {
            socket.write(encodeWsFrame(0x1, '{"__rsw_ready":true}', false, true));
            for (const qf of queuedFrames.splice(0)) {
              up.write(encodeWsFrame(qf.opcode, qf.payload, true, qf.fin));
            }
          } catch {
            cleanup(1011, "Bridge write error");
            return;
          }
          if (remainder.length > 0) {
            upstreamParser(remainder);
          }
        } else {
          upstreamParser(chunk);
        }
      });

      up.on("error", () => {
        clearTimeout(hsTimer);
        cleanup(1011, "Upstream socket error");
      });
      up.on("close", () => {
        clearTimeout(hsTimer);
        if (!closed) cleanup(1000, "Upstream closed");
      });
    }

    const clientParser = createWsParser(
      true,
      ({ fin, opcode, payload }) => {
        if (closed) return;
        if (opcode === 0x8) {
          cleanup(1000, "Client closed");
          return;
        }
        if (opcode === 0x9) {
          try {
            socket.write(encodeWsFrame(0xa, payload, false, true));
          } catch {}
          return;
        }
        if (opcode === 0xa) {
          return;
        }

        if (!authed) {
          if (opcode !== 0x1) {
            cleanup(4002, "Expected JSON auth text frame");
            return;
          }
          let msg;
          try {
            msg = JSON.parse(payload.toString("utf8"));
          } catch {
            cleanup(4002, "Invalid auth JSON");
            return;
          }
          if (!msg || msg.__rsw_auth !== true || typeof msg.cookie !== "string" || !msg.cookie.trim()) {
            cleanup(4003, "Missing auth cookie");
            return;
          }
          authed = true;
          clearTimeout(authTimer);
          connectUpstream(msg.cookie, msg.userAgent);
          return;
        }

        if (!upstreamReady || !upstreamSocket || upstreamSocket.destroyed) {
          if (queuedFrames.length < 32) {
            queuedFrames.push({ fin, opcode, payload });
          }
          return;
        }
        try {
          upstreamSocket.write(encodeWsFrame(opcode, payload, true, fin));
        } catch {
          cleanup(1011, "Upstream write failed");
        }
      },
      () => cleanup(1002, "Client protocol error"),
    );

    socket.on("data", clientParser);
    socket.on("error", () => cleanup(1006, "Client socket error"));
    socket.on("close", () => {
      if (!closed) cleanup(1000, "Client disconnected");
    });
    if (head && head.length > 0) {
      clientParser(head);
    }
    return true;
  }

  return { handleUpgrade };
}
