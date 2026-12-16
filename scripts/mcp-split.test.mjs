import test from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";

async function freePorts() {
  const sockets = [net.createServer(), net.createServer(), net.createServer()];
  try {
    await Promise.all(sockets.map((s) => once(s.listen(0, "127.0.0.1"), "listening")));
    return sockets.map((s) => s.address().port);
  } finally {
    for (const s of sockets) s.close();
  }
}

async function ready(url) {
  for (let i = 0; i < 100; i++) {
    const res = await fetch(url).catch(() => null);
    if (res?.ok) return;
    await delay(50);
  }
  assert.fail(`Service did not become ready at ${url}`);
}

async function stop(child) {
  if (child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, "exit");
  child.kill();
  await exited;
}

test("MCP WebSocket, OAuth and an open SSE call survive web replacement", { timeout: 20000 }, async (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rustudio-split-"));
  const [front, web, mcp] = await freePorts();
  const base = `http://127.0.0.1:${front}`;
  const config = path.join(dir, "router.cfg");
  const cfg = fs.readFileSync(new URL("../tools/web/services/router.cfg", import.meta.url), "utf8");
  fs.writeFileSync(config, cfg
    .replace(":8088", `:${front}`).replace(":8089", `:${web}`).replace(":8090", `:${mcp}`));
  const children = [];
  t.after(async () => {
    await Promise.all(children.map(stop));
    fs.rmSync(dir, { recursive: true, force: true });
  });
  function start(command, args, env) {
    const child = spawn(command, args, {
      cwd: import.meta.dirname,
      stdio: ["ignore", "ignore", "inherit"],
      env: { PATH: process.env.PATH, ...env },
    });
    children.push(child);
    return child;
  }
  const unusedState = path.join(dir, "unused.json");
  const startWeb = () => start(process.execPath, ["serve-web.mjs"], {
    PORT: web, HOSTS: "127.0.0.1", MCP_EMBEDDED: "0", MCP_STATE_FILE: unusedState,
  });
  execFileSync("haproxy", ["-c", "-f", config]);
  const first = startWeb();
  start(process.execPath, ["serve-mcp.mjs"], { PORT: mcp, MCP_STATE_FILE: path.join(dir, "state.json") });
  start("haproxy", ["-W", "-db", "-f", config]);
  await ready(base + "/__health");
  await ready(base + "/__mcp_health");
  assert.equal((await fetch(`http://127.0.0.1:${web}/__mcp_health`)).status, 404);
  assert.equal((await fetch(`http://127.0.0.1:${mcp}/__health`)).status, 404);

  const session = "splitTest123";
  const token = "test-token-123456789abcdef";
  const ws = new WebSocket(`ws://127.0.0.1:${front}/__mcp_ws`);
  t.after(() => ws.close());
  await once(ws, "open");
  ws.send(JSON.stringify({ type: "register", session, token, require_token: true }));
  const [registered] = await once(ws, "message");
  const endpoint = `${base}/__mcp/${session}`;
  assert.equal(JSON.parse(registered.data).mcp_url, endpoint);
  const call = (id) => fetch(endpoint, {
    method: "POST",
    headers: { Authorization: `Bearer ${token}`, Accept: "application/json, text/event-stream", "Content-Type": "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", method: "tools/call", id, params: { name: "test" } }),
  });
  const nextRequest = () => new Promise((resolve) => {
    function receive(event) {
      const msg = JSON.parse(event.data);
      if (msg.type !== "request") return;
      ws.removeEventListener("message", receive);
      resolve(() => ws.send(JSON.stringify({
        type: "response", id: msg.id, response: { jsonrpc: "2.0", id: msg.message.id, result: { isError: false } },
      })));
    }
    ws.addEventListener("message", receive);
  });

  const [reply, stream] = await Promise.all([nextRequest(), call(1)]);
  assert.match(stream.headers.get("content-type"), /text\/event-stream/);
  await stop(first);
  assert.equal(fs.existsSync(unusedState), false);
  assert.equal((await fetch(base + "/__health")).status, 503);
  for (const route of ["/.well-known/oauth-authorization-server", "/.well-known/openid-configuration"]) {
    const metadata = await (await fetch(base + route)).json();
    assert.equal(metadata.issuer, base);
  }
  assert.equal((await fetch(base + "/__mcp_oauth/token", { method: "OPTIONS" })).status, 204);
  assert.equal((await fetch(base + "/.well-known/oauth-protected-resource/__mcp/" + session)).status, 200);
  assert.equal((await (await fetch(base + "/__mcp_health")).json()).active_tabs, 1);
  startWeb();
  await ready(base + "/__health");
  assert.equal(ws.readyState, WebSocket.OPEN);
  reply();
  assert.match(await stream.text(), /"isError":false/);
  const second = nextRequest();
  const response = call(2);
  const replyAgain = await second;
  replyAgain();
  assert.equal((await (await response).json()).result.isError, false);
});
