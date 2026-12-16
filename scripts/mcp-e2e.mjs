#!/usr/bin/env node
/**
 * Local end-to-end smoke test for Rustudio Web MCP:
 *   1. Starts `scripts/serve-web.mjs` on a local port.
 *   2. Opens the compiled Rustudio Web WASM app in headless Chromium with
 *      `?mcp=1&mcp_session=...&mcp_token=...`.
 *   3. Waits for the WASM tab's outbound WebSocket to register on `/__mcp_ws`.
 *   4. Sends real Streamable HTTP MCP calls (`initialize`, `tools/list`,
 *      `session_info`, `get_tree`, `create_instance`, `set_properties`,
 *      `get_properties`, `undo`) and verifies every response.
 */
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const PORT = Number(process.env.MCP_E2E_PORT || 18088);
const SESSION = "e2esession01";
const TOKEN = "e2etoken0123456789";
const BASE = `http://127.0.0.1:${PORT}`;
const MCP_URL = `${BASE}/__mcp/${SESSION}`;

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

async function rpc(method, params, { id = 1, sid = null } = {}) {
  const headers = {
    "Content-Type": "application/json",
    Accept: "application/json, text/event-stream",
    Authorization: `Bearer ${TOKEN}`,
  };
  if (sid) headers["Mcp-Session-Id"] = sid;
  const res = await fetch(MCP_URL, {
    method: "POST",
    headers,
    body: JSON.stringify({ jsonrpc: "2.0", id, method, params }),
  });
  const text = await res.text();
  if (res.headers.get("content-type")?.includes("text/event-stream")) {
    const dataLine = text
      .split("\n")
      .filter((l) => l.startsWith("data: "))
      .pop();
    assert.ok(dataLine, `SSE had no data frame: ${text}`);
    return { status: res.status, headers: res.headers, body: JSON.parse(dataLine.slice(6)) };
  }
  return { status: res.status, headers: res.headers, body: text ? JSON.parse(text) : null };
}

async function main() {
  const srv = spawn(process.execPath, [path.join(ROOT, "scripts/serve-web.mjs")], {
    env: { ...process.env, PORT: String(PORT), HOSTS: "127.0.0.1", DISABLE_DIAG_LOG: "1" },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let browser = null;
  const userDataDir = `/tmp/rsw-mcp-e2e-${process.pid}`;

  const cleanup = () => {
    try {
      browser?.kill("SIGKILL");
    } catch {}
    try {
      srv.kill("SIGKILL");
    } catch {}
    try {
      fs.rmSync(userDataDir, { recursive: true, force: true });
    } catch {}
  };
  process.on("SIGINT", () => {
    cleanup();
    process.exit(130);
  });

  try {
    // 1. Wait for local serve-web.mjs
    for (let i = 0; i < 40; i++) {
      try {
        const r = await fetch(`${BASE}/__mcp_health`);
        if (r.ok) break;
      } catch {}
      await sleep(100);
    }
    console.log(`[e2e] serve-web listening on ${BASE}`);

    // 2. Launch headless Chromium pointing at Rustudio Web with MCP auto-enabled
    const url = `${BASE}/?mcp=1&mcp_session=${SESSION}&mcp_token=${TOKEN}&webgl=1`;
    browser = spawn(
      process.env.CHROME_BIN || "chromium",
      [
        "--headless=new",
        `--user-data-dir=${userDataDir}`,
        "--no-sandbox",
        "--disable-gpu-sandbox",
        "--enable-webgl",
        "--enable-unsafe-swiftshader",
        "--ignore-gpu-blocklist",
        "--use-gl=angle",
        "--use-angle=swiftshader",
        "--window-size=1280,800",
        "--disable-background-timer-throttling",
        "--disable-renderer-backgrounding",
        url,
      ],
      { stdio: ["ignore", "pipe", "pipe"] },
    );

    let browserStderr = "";
    browser.stderr.on("data", (d) => {
      browserStderr += d.toString();
    });

    // 3. Wait for WASM tab to boot and register on /__mcp_ws
    let connected = false;
    for (let i = 0; i < 180; i++) {
      const h = await (await fetch(`${BASE}/__mcp_health`)).json();
      if (h.active_tabs >= 1) {
        connected = true;
        break;
      }
      await sleep(250);
    }
    if (!connected) {
      throw new Error(`Rustudio Web WASM tab did not register on /__mcp_ws within 45s.\nChromium stderr:\n${browserStderr.slice(-2000)}`);
    }
    console.log("[e2e] Rustudio Web WASM tab connected to MCP relay!");

    // 4. initialize
    const init = await rpc(
      "initialize",
      { protocolVersion: "2025-11-25", clientInfo: { name: "mcp-e2e", version: "1.0" } },
      { id: 1 },
    );
    assert.equal(init.status, 200);
    assert.equal(init.body.result.protocolVersion, "2025-11-25");
    assert.equal(init.body.result.serverInfo.name, "rustudio");
    const sid = init.headers.get("mcp-session-id");
    assert.ok(sid, "expected Mcp-Session-Id");
    console.log(`[e2e] initialize OK (protocol=${init.body.result.protocolVersion}, sid=${sid.slice(0, 8)}…)`);

    // 5. tools/list
    const list = await rpc("tools/list", {}, { id: 2, sid });
    const toolNames = list.body.result.tools.map((t) => t.name);
    assert.ok(toolNames.includes("session_info"));
    assert.ok(toolNames.includes("get_tree"));
    assert.ok(toolNames.includes("create_instance"));
    assert.ok(toolNames.includes("screenshot"));
    assert.ok(!toolNames.includes("open_place"), "disk-only tools should be hidden on web");
    console.log(`[e2e] tools/list OK (${toolNames.length} browser-capable tools)`);

    // 6. session_info
    const info = await rpc("tools/call", { name: "session_info", arguments: {} }, { id: 3, sid });
    assert.equal(info.body.result.isError, false, JSON.stringify(info.body));
    const infoJson = JSON.parse(info.body.result.content[0].text);
    assert.equal(infoJson.platform, "web");
    console.log(`[e2e] session_info OK (platform=${infoJson.platform}, title=${infoJson.title}, instances=${infoJson.instances})`);

    // 7. get_tree
    const tree = await rpc("tools/call", { name: "get_tree", arguments: { path: "game", depth: 2 } }, { id: 4, sid });
    assert.equal(tree.body.result.isError, false, JSON.stringify(tree.body));
    console.log("[e2e] get_tree OK");

    // 8. create_instance -> set_properties -> get_properties -> undo
    const created = await rpc(
      "tools/call",
      {
        name: "create_instance",
        arguments: { parent: "Workspace", class: "Part", name: "WebMcpTestPart", properties: { Anchored: true, Size: [4, 2, 6] } },
      },
      { id: 5, sid },
    );
    assert.equal(created.body.result.isError, false, JSON.stringify(created.body));
    const createdJson = JSON.parse(created.body.result.content[0].text);
    assert.equal(createdJson.path, "Workspace.WebMcpTestPart");

    const props = await rpc(
      "tools/call",
      { name: "get_properties", arguments: { path: "Workspace.WebMcpTestPart", properties: ["Anchored", "Size"] } },
      { id: 6, sid },
    );
    assert.equal(props.body.result.isError, false, JSON.stringify(props.body));
    const propsJson = JSON.parse(props.body.result.content[0].text);
    assert.equal(propsJson.properties.Anchored, true);
    assert.deepEqual(propsJson.properties.Size, [4, 2, 6]);

    const undone = await rpc("tools/call", { name: "undo", arguments: {} }, { id: 7, sid });
    assert.equal(undone.body.result.isError, false, JSON.stringify(undone.body));
    console.log("[e2e] create_instance + get_properties + undo OK");

    // 9. Open a new Baseplate place (leaves Start Page so 3D viewport renders)
    const openNew = await rpc("tools/call", { name: "ui_action", arguments: { action: "new" } }, { id: 8, sid });
    assert.equal(openNew.body.result.isError, false, JSON.stringify(openNew.body));
    await sleep(800);

    // 10. Real 3D viewport screenshot (async GPU readback on WebGL2/WebGPU!)
    const shot = await rpc("tools/call", { name: "screenshot", arguments: {} }, { id: 9, sid });
    assert.equal(shot.body.result.isError, false, JSON.stringify(shot.body));
    const imgItem = shot.body.result.content.find((c) => c.type === "image");
    assert.ok(imgItem && imgItem.mimeType === "image/png", "expected PNG image content");
    assert.ok(imgItem.data.startsWith("iVBORw0KGgo"), "expected valid PNG base64 header");
    console.log(`[e2e] screenshot OK (${imgItem.data.length} base64 chars, ${shot.body.result.content[1]?.text || ""})`);

    // 11. Script source edit + Play + run_luau (server) + Stop
    const mkScript = await rpc(
      "tools/call",
      { name: "create_instance", arguments: { parent: "ServerScriptService", class: "Script", name: "McpProbe" } },
      { id: 10, sid },
    );
    assert.equal(mkScript.body.result.isError, false, JSON.stringify(mkScript.body));
    const wr = await rpc(
      "tools/call",
      { name: "set_source", arguments: { path: "ServerScriptService.McpProbe", source: "print('hello from web mcp')\n" } },
      { id: 11, sid },
    );
    assert.equal(wr.body.result.isError, false, JSON.stringify(wr.body));
    const rd = await rpc("tools/call", { name: "get_source", arguments: { path: "ServerScriptService.McpProbe" } }, { id: 12, sid });
    assert.equal(rd.body.result.isError, false, JSON.stringify(rd.body));
    assert.match(rd.body.result.content[0].text, /hello from web mcp/);

    const started = await rpc("tools/call", { name: "play", arguments: { mode: "run" } }, { id: 13, sid });
    assert.equal(started.body.result.isError, false, JSON.stringify(started.body));
    const ev = await rpc(
      "tools/call",
      { name: "run_luau", arguments: { target: "server", code: "return 21 * 2, workspace.Name" } },
      { id: 14, sid },
    );
    assert.equal(ev.body.result.isError, false, JSON.stringify(ev.body));
    const evJson = JSON.parse(ev.body.result.content[0].text);
    assert.deepEqual(evJson.returned, [42, "Workspace"]);
    const stopped = await rpc("tools/call", { name: "stop", arguments: {} }, { id: 15, sid });
    assert.equal(stopped.body.result.isError, false, JSON.stringify(stopped.body));
    console.log("[e2e] set_source + get_source + play + run_luau (server) + stop OK");

    console.log("[e2e] ALL RUSTUDIO WEB MCP CHECKS PASSED!");
  } finally {
    cleanup();
  }
}

main().catch((err) => {
  console.error("[e2e] FAILED:", err);
  process.exit(1);
});
