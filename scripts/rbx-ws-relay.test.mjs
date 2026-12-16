import assert from "node:assert/strict";
import crypto from "node:crypto";
import http from "node:http";
import net from "node:net";
import test from "node:test";
import { createRbxWsRelay } from "./rbx-ws-relay.mjs";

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

function maskedTextFrame(text) {
  const payload = Buffer.from(text, "utf8");
  const mask = crypto.randomBytes(4);
  const out = Buffer.allocUnsafe(2 + 4 + payload.length);
  out[0] = 0x81;
  out[1] = 0x80 | payload.length;
  mask.copy(out, 2);
  for (let i = 0; i < payload.length; i++) out[6 + i] = payload[i] ^ mask[i & 3];
  return out;
}

test("rbx-ws-relay rejects disallowed hosts and ignores non-matching paths", async () => {
  const srv = http.createServer((_req, res) => res.end("ok"));
  const relay = createRbxWsRelay();
  let fellThrough = false;
  srv.on("upgrade", (req, socket, head) => {
    if (relay.handleUpgrade(req, socket, head)) return;
    fellThrough = true;
    socket.end("HTTP/1.1 404 Not Found\r\n\r\n");
  });
  await new Promise((r) => srv.listen(0, "127.0.0.1", r));
  const { port } = srv.address();

  try {
    const r1 = await rawUpgrade(port, "/__rbx_ws/apis.roblox.com/userhub");
    assert.equal(r1.status, 403);
    r1.socket.destroy();

    const r2 = await rawUpgrade(port, "/__rbx_ws/evil.example.com/userhub");
    assert.equal(r2.status, 403);
    r2.socket.destroy();

    const r3 = await rawUpgrade(port, "/__other");
    assert.equal(r3.status, 404);
    assert.equal(fellThrough, true);
    r3.socket.destroy();
  } finally {
    srv.close();
  }
});

test("rbx-ws-relay accepts realtime host upgrade and closes on invalid auth frame", async () => {
  const srv = http.createServer((_req, res) => res.end("ok"));
  const relay = createRbxWsRelay();
  srv.on("upgrade", (req, socket, head) => {
    relay.handleUpgrade(req, socket, head);
  });
  await new Promise((r) => srv.listen(0, "127.0.0.1", r));
  const { port } = srv.address();

  try {
    const r = await rawUpgrade(port, "/__rbx_ws/realtime-signalr.roblox.com/userhub");
    assert.equal(r.status, 101);
    const closed = new Promise((resolve) => r.socket.on("close", () => resolve(true)));
    r.socket.write(maskedTextFrame('{"not_auth":true}'));
    assert.equal(await closed, true);
  } finally {
    srv.close();
  }
});
