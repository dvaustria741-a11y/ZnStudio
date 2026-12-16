import assert from "node:assert/strict";
import crypto from "node:crypto";
import http from "node:http";
import net from "node:net";
import test from "node:test";
import { attachUdpRelay, validateUdpTarget } from "./tc-udp-relay.mjs";

function rawUpgrade(port, reqPath, extraHeaders = {}) {
  return new Promise((resolve, reject) => {
    const key = crypto.randomBytes(16).toString("base64");
    const socket = net.createConnection({ host: "127.0.0.1", port }, () => {
      const lines = [
        `GET ${reqPath} HTTP/1.1`,
        `Host: 127.0.0.1:${port}`,
        "Upgrade: websocket",
        "Connection: Upgrade",
        `Sec-WebSocket-Key: ${key}`,
        "Sec-WebSocket-Version: 13",
      ];
      for (const [k, v] of Object.entries(extraHeaders)) {
        lines.push(`${k}: ${v}`);
      }
      socket.write(lines.join("\r\n") + "\r\n\r\n");
    });

    let buf = "";
    const onData = (chunk) => {
      buf += chunk.toString("utf8");
      const idx = buf.indexOf("\r\n\r\n");
      if (idx !== -1) {
        socket.off("data", onData);
        const head = buf.slice(0, idx);
        const status = Number(head.split("\r\n")[0].split(" ")[1]);
        resolve({ status, head, socket });
      }
    };
    socket.on("data", onData);
    socket.on("error", reject);
  });
}

test("validateUdpTarget allows only Roblox 128.116.0.0/16 high ports by default", () => {
  assert.equal(validateUdpTarget("128.116.63.33", "64852").ok, true);
  assert.equal(validateUdpTarget("128.116.63.33", "53").ok, false);
  assert.equal(validateUdpTarget("1.1.1.1", "53000").ok, false);
  assert.equal(validateUdpTarget("127.0.0.1", "53000").ok, false);
  assert.equal(validateUdpTarget("127.0.0.1", "53000", { allowLoopback: true }).ok, true);
  assert.equal(validateUdpTarget("192.168.1.1", "53000", { allowAnyPublic: true }).ok, false);
});

test("enforces allowedOrigins, per-IP CF-Connecting-IP cap, and global cap", async () => {
  const srv = http.createServer();
  attachUdpRelay(srv, {
    allowedOrigins: "https://web.rustudio.org",
    maxPerIp: 2,
    maxConns: 3,
  });
  await new Promise((r) => srv.listen(0, "127.0.0.1", r));
  const { port } = srv.address();
  const openSockets = [];

  try {
    // Missing or wrong Origin -> 403
    const noOrigin = await rawUpgrade(port, "/__tc_udp?host=128.116.63.33&port=64852");
    assert.equal(noOrigin.status, 403);
    noOrigin.socket.destroy();

    const badOrigin = await rawUpgrade(port, "/__tc_udp?host=128.116.63.33&port=64852", {
      Origin: "https://evil.example",
    });
    assert.equal(badOrigin.status, 403);
    badOrigin.socket.destroy();

    // Non-Roblox target -> 403 even with valid Origin
    const badTarget = await rawUpgrade(port, "/__tc_udp?host=8.8.8.8&port=5353", {
      Origin: "https://web.rustudio.org",
    });
    assert.equal(badTarget.status, 403);
    badTarget.socket.destroy();

    // Per-IP cap = 2 for IP A
    for (let i = 0; i < 2; i++) {
      const ok = await rawUpgrade(port, "/__tc_udp?host=128.116.63.33&port=64852", {
        Origin: "https://web.rustudio.org",
        "CF-Connecting-IP": "203.0.113.10",
      });
      assert.equal(ok.status, 101);
      openSockets.push(ok.socket);
    }
    const overIp = await rawUpgrade(port, "/__tc_udp?host=128.116.63.33&port=64852", {
      Origin: "https://web.rustudio.org",
      "CF-Connecting-IP": "203.0.113.10",
    });
    assert.equal(overIp.status, 429);
    overIp.socket.destroy();

    // IP B takes 3rd global slot -> 101, then 4th fails global cap -> 429
    const ipB = await rawUpgrade(port, "/__tc_udp?host=128.116.63.33&port=64852", {
      Origin: "https://web.rustudio.org",
      "CF-Connecting-IP": "203.0.113.11",
    });
    assert.equal(ipB.status, 101);
    openSockets.push(ipB.socket);

    const overGlobal = await rawUpgrade(port, "/__tc_udp?host=128.116.63.33&port=64852", {
      Origin: "https://web.rustudio.org",
      "CF-Connecting-IP": "203.0.113.12",
    });
    assert.equal(overGlobal.status, 429);
    overGlobal.socket.destroy();

    // Closing one socket frees its slot
    const first = openSockets.shift();
    first.destroy();
    await new Promise((r) => setTimeout(r, 50));

    const reused = await rawUpgrade(port, "/__tc_udp?host=128.116.63.33&port=64852", {
      Origin: "https://web.rustudio.org",
      "CF-Connecting-IP": "203.0.113.10",
    });
    assert.equal(reused.status, 101);
    openSockets.push(reused.socket);
  } finally {
    for (const s of openSockets) s.destroy();
    srv.closeAllConnections?.();
    await new Promise((r) => srv.close(r));
  }
});

test("sends periodic WebSocket pings and pong resets idle timeout", async () => {
  const srv = http.createServer();
  attachUdpRelay(srv, {
    idleTimeoutMs: 140,
    pingIntervalMs: 50,
  });
  await new Promise((r) => srv.listen(0, "127.0.0.1", r));
  const { port } = srv.address();

  let socket = null;
  try {
    const res = await rawUpgrade(port, "/__tc_udp?host=128.116.63.33&port=64852");
    assert.equal(res.status, 101);
    socket = res.socket;

    let pings = 0;
    let closed = false;
    socket.on("end", () => {
      closed = true;
    });
    socket.on("close", () => {
      closed = true;
    });
    socket.on("data", (chunk) => {
      for (let i = 0; i + 1 < chunk.length; i += 2) {
        if (chunk[i] === 0x89 && chunk[i + 1] === 0x00) {
          pings += 1;
          // Reply with masked empty Pong (FIN + opcode 0xa, MASK bit + len 0, 4-byte mask key).
          socket.write(Buffer.from([0x8a, 0x80, 0x11, 0x22, 0x33, 0x44]));
        }
      }
    });

    // Survives past idleTimeoutMs (140ms) because client answers pings with pongs.
    await new Promise((r) => setTimeout(r, 220));
    assert.ok(pings >= 2, `expected at least 2 pings, got ${pings}`);
    assert.equal(closed, false, "connection should stay alive while pongs arrive");
  } finally {
    socket?.destroy();
    srv.closeAllConnections?.();
    await new Promise((r) => srv.close(r));
  }
});
