import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { EventEmitter } from "node:events";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createMcpRelay, isAllowedRedirectUri, isPublicMetadataAddress } from "./mcp-relay.mjs";

test("Metadata resolution accepts only public destination addresses", () => {
  for (const address of ["127.0.0.1", "::1", "10.0.0.1", "192.0.2.1", "fe80::1", "2001:db8::1", "not an address"]) {
    assert.equal(isPublicMetadataAddress(address), false);
  }
  assert.equal(isPublicMetadataAddress("1.1.1.1"), true);
  assert.equal(isPublicMetadataAddress("2606:4700:4700::1111"), true);
});

function base64url(buf) {
  return Buffer.from(buf).toString("base64").replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/g, "");
}

function startServer(opts = {}) {
  const relay = createMcpRelay(opts);
  const server = http.createServer((req, res) => {
    relay.handleHttp(req, res).then((handled) => {
      if (!handled) {
        res.writeHead(404);
        res.end("not found");
      }
    });
  });
  server.on("upgrade", (req, socket, head) => relay.handleUpgrade(req, socket, head));
  return new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      resolve({
        port,
        base: `http://127.0.0.1:${port}`,
        wsUrl: `ws://127.0.0.1:${port}/__mcp_ws`,
        relay,
        close: () =>
          new Promise((r) => {
            relay.close();
            server.close(() => r());
          }),
      });
    });
  });
}

function connectTab(wsUrl, { session, token, onRequest, onAuthRequest }) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(wsUrl);
    const messages = [];
    ws.addEventListener("open", () => {
      ws.send(JSON.stringify({ type: "register", session, token, require_token: true, info: { title: "TestPlace" } }));
    });
    ws.addEventListener("message", async (ev) => {
      const msg = JSON.parse(String(ev.data));
      messages.push(msg);
      if (msg.type === "registered") {
        resolve({ ws, messages, registered: msg });
      } else if (msg.type === "request" && onRequest) {
        const res = await onRequest(msg);
        ws.send(JSON.stringify({ type: "response", id: msg.id, response: res.response, initialized: res.initialized ?? null }));
      } else if (msg.type === "auth_request" && onAuthRequest) {
        const approved = await onAuthRequest(msg);
        ws.send(JSON.stringify({ type: "auth_decision", auth_id: msg.auth_id, approved }));
      }
    });
    ws.addEventListener("error", (err) => reject(err));
  });
}

test("a peer reset during a rejected upgrade is contained to the socket", () => {
  const relay = createMcpRelay();
  try {
    const socket = new EventEmitter();
    socket.end = () => {};
    socket.destroy = () => { socket.destroyed = true; };
    assert.equal(relay.handleUpgrade({ url: "/__mcp_ws", headers: {} }, socket), true);
    socket.emit("error", Object.assign(new Error("read ECONNRESET"), { code: "ECONNRESET" }));
    assert.equal(socket.destroyed, true);
  } finally {
    relay.close();
  }
});

test("upgrade bytes and a large split frame preserve ordering across reads", () => {
  const relay = createMcpRelay();
  const socket = new EventEmitter();
  socket.setNoDelay = socket.write = socket.end = () => {};
  const frame = (obj) => {
    const raw = Buffer.from(JSON.stringify(obj));
    const mask = Buffer.from([11, 22, 33, 44]);
    const header = raw.length < 126 ? Buffer.from([0x81, 0x80 | raw.length]) : Buffer.alloc(10);
    if (header.length === 10) {
      header[0] = 0x81;
      header[1] = 0xff;
      header.writeBigUInt64BE(BigInt(raw.length), 2);
    }
    for (let i = 0; i < raw.length; i++) raw[i] ^= mask[i % 4];
    return Buffer.concat([header, mask, raw]);
  };
  try {
    const req = { url: "/__mcp_ws", headers: { upgrade: "websocket", "sec-websocket-key": "test" } };
    const head = frame({ type: "register", session: "testsession", token: "test" });
    relay.handleUpgrade(req, socket, head);
    const info = { title: "a".repeat(1024 * 1024) };
    const bytes = Buffer.concat([frame({ type: "settings", info }), frame({ type: "visibility", visible: false })]);
    for (let i = 0; i < bytes.length; i += 1031) socket.emit("data", bytes.subarray(i, i + 1031));
    const session = relay._sessions.get("testsession");
    assert.deepEqual(session.info, info);
    assert.equal(session.visible, false);
    assert.equal(session.ws.buf.buffer.byteLength, 0);
    assert.equal(session.ws.partial, null);
  } finally {
    relay.close();
  }
});

test("presence changes coalesce but token changes and shutdown still save promptly", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rsw-save-"));
  const stateFile = path.join(dir, "state.json");
  const srv = await startServer({ stateFile });
  const saved = () => JSON.parse(fs.readFileSync(stateFile, "utf8")).sessions[0][1];
  try {
    const tab = await connectTab(srv.wsUrl, { session: "saveTest1", token: "initial" });
    srv.relay.flushStateSync();
    tab.ws.send(JSON.stringify({ type: "settings", token: "initial", info: { title: "Edited" } }));
    await new Promise(r => setTimeout(r, 750));
    assert.equal(srv.relay._sessions.get("saveTest1").info.title, "Edited");
    assert.equal(saved().info.title, "TestPlace");
    tab.ws.send(JSON.stringify({ type: "settings", token: "rotated" }));
    for (let i = 0; i < 60 && saved().token !== "rotated"; i++) await new Promise(r => setTimeout(r, 25));
    assert.equal(saved().token, "rotated");
    assert.equal(saved().info.title, "Edited");
    tab.ws.close();
    await new Promise(r => tab.ws.addEventListener("close", r));
  } finally {
    await srv.close();
    try {
      assert.ok(saved().disconnectedAt);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  }
});

test("Streamable HTTP round-trip: auth, initialize, tools/call, CORS, disconnect", async () => {
  const srv = await startServer();
  try {
    const session = "sess12345678";
    const token = "secret-token-abcdef0123456789";

    const tab = await connectTab(srv.wsUrl, {
      session,
      token,
      onRequest(req) {
        const m = req.message;
        if (m.method === "initialize") {
          return {
            initialized: m.params?.clientInfo?.name || "client",
            response: {
              jsonrpc: "2.0",
              id: m.id,
              result: { protocolVersion: "2025-11-25", serverInfo: { name: "rustudio" }, capabilities: { tools: {} } },
            },
          };
        }
        if (m.method === "tools/call") {
          return {
            response: {
              jsonrpc: "2.0",
              id: m.id,
              result: { content: [{ type: "text", text: `ran ${m.params.name}` }], isError: false },
            },
          };
        }
        return { response: { jsonrpc: "2.0", id: m.id, result: {} } };
      },
    });
    assert.equal(tab.registered.mcp_url, `${srv.base}/__mcp/${session}`);

    // 1. CORS preflight
    const opt = await fetch(`${srv.base}/__mcp/${session}`, {
      method: "OPTIONS",
      headers: { Origin: "https://inspector.modelcontextprotocol.io" },
    });
    assert.equal(opt.status, 204);
    assert.equal(opt.headers.get("access-control-allow-origin"), "https://inspector.modelcontextprotocol.io");
    assert.equal(opt.headers.get("access-control-allow-private-network"), "true");

    // 2. Unauthorized -> 401 + RFC 9728 WWW-Authenticate
    const unauth = await fetch(`${srv.base}/__mcp/${session}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize" }),
    });
    assert.equal(unauth.status, 401);
    assert.match(unauth.headers.get("www-authenticate") || "", /resource_metadata=/);

    // 3. Authorized initialize -> Mcp-Session-Id header
    const initRes = await fetch(`${srv.base}/__mcp/${session}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { clientInfo: { name: "claude-code" } } }),
    });
    assert.equal(initRes.status, 200);
    const mcpSid = initRes.headers.get("mcp-session-id");
    assert.ok(mcpSid && mcpSid.length >= 16);
    const initBody = await initRes.json();
    assert.equal(initBody.result.serverInfo.name, "rustudio");

    // 4. Notification -> 202
    const notif = await fetch(`${srv.base}/__mcp/${session}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}`, "Mcp-Session-Id": mcpSid },
      body: JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" }),
    });
    assert.equal(notif.status, 202);

    // 5. tools/call
    const callRes = await fetch(`${srv.base}/__mcp/${session}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}`, "Mcp-Session-Id": mcpSid },
      body: JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "get_tree", arguments: {} } }),
    });
    assert.equal(callRes.status, 200);
    const callJson = await callRes.json();
    assert.equal(callJson.result.isError, false);
    assert.equal(callJson.result.content[0].text, "ran get_tree");

    // 6. Close tab (simulates iOS Safari background drop) -> clear tool error
    tab.ws.close();
    await new Promise((r) => setTimeout(r, 50));
    const offline = await fetch(`${srv.base}/__mcp/${session}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: JSON.stringify({ jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "get_tree", arguments: {} } }),
    });
    const offlineJson = await offline.json();
    assert.equal(offlineJson.result.isError, true);
    assert.match(offlineJson.result.content[0].text, /disconnected|backgrounded/i);
  } finally {
    await srv.close();
  }
});

test("OAuth 2.1 full flow: discovery, DCR, PKCE S256, in-tab approval, refresh, revoke", async () => {
  const srv = await startServer();
  try {
    const session = "oauthsess98765";
    const token = "tab-secret-0123456789abcdef";

    const tab = await connectTab(srv.wsUrl, {
      session,
      token,
      onRequest(req) {
        return {
          response: {
            jsonrpc: "2.0",
            id: req.message.id,
            result: { content: [{ type: "text", text: `ok by ${req.client}` }], isError: false },
          },
        };
      },
      onAuthRequest() {
        return true; // user taps Allow inside Rustudio Web
      },
    });

    // 1. RFC 9728 Protected Resource Metadata
    const prm = await (await fetch(`${srv.base}/.well-known/oauth-protected-resource/__mcp/${session}`)).json();
    assert.equal(prm.resource, `${srv.base}/__mcp/${session}`);
    assert.deepEqual(prm.authorization_servers, [srv.base]);

    // 2. RFC 8414 Authorization Server Metadata
    const asMeta = await (await fetch(`${srv.base}/.well-known/oauth-authorization-server`)).json();
    assert.equal(asMeta.client_id_metadata_document_supported, true);
    assert.deepEqual(asMeta.code_challenge_methods_supported, ["S256"]);

    // 3. RFC 7591 Dynamic Client Registration
    const reg = await (
      await fetch(asMeta.registration_endpoint, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          client_name: "Web MCP Client",
          redirect_uris: ["https://claude.ai/api/mcp/auth_callback"],
        }),
      })
    ).json();
    assert.ok(reg.client_id.startsWith("rsw_"));

    // 4. Authorize with PKCE S256 -> tab auto-approves via WS
    const verifier = base64url(crypto.randomBytes(32));
    const challenge = base64url(crypto.createHash("sha256").update(verifier).digest());
    const authUrl = new URL(asMeta.authorization_endpoint);
    authUrl.searchParams.set("response_type", "code");
    authUrl.searchParams.set("client_id", reg.client_id);
    authUrl.searchParams.set("redirect_uri", "https://claude.ai/api/mcp/auth_callback");
    authUrl.searchParams.set("code_challenge", challenge);
    authUrl.searchParams.set("code_challenge_method", "S256");
    authUrl.searchParams.set("state", "xyz");
    authUrl.searchParams.set("resource", `${srv.base}/__mcp/${session}`);

    const consentHtml = await (await fetch(authUrl)).text();
    const authIdMatch = /name="auth_id" value="([^"]+)"/.exec(consentHtml);
    assert.ok(authIdMatch, "consent page should carry auth_id");

    // Wait briefly for in-tab approval message round-trip
    await new Promise((r) => setTimeout(r, 50));
    const status = await (await fetch(`${srv.base}/__mcp_oauth/status?auth_id=${authIdMatch[1]}`)).json();
    assert.equal(status.status, "approved");
    const callbackUrl = new URL(status.redirect);
    assert.equal(callbackUrl.searchParams.get("state"), "xyz");
    const code = callbackUrl.searchParams.get("code");
    assert.ok(code);

    // 5. Token exchange with PKCE verifier
    const tokRes = await fetch(asMeta.token_endpoint, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({
        grant_type: "authorization_code",
        code,
        code_verifier: verifier,
        redirect_uri: "https://claude.ai/api/mcp/auth_callback",
      }),
    });
    assert.equal(tokRes.status, 200);
    const tok = await tokRes.json();
    assert.ok(tok.access_token.startsWith("rsw_at_"));
    assert.ok(tok.refresh_token.startsWith("rsw_rt_"));

    // 6. Call MCP using OAuth access token
    const callRes = await (
      await fetch(`${srv.base}/__mcp/${session}`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${tok.access_token}` },
        body: JSON.stringify({ jsonrpc: "2.0", id: 10, method: "tools/call", params: { name: "session_info" } }),
      })
    ).json();
    assert.equal(callRes.result.content[0].text, "ok by Web MCP Client");

    // 7. Refresh token works
    const refRes = await (
      await fetch(asMeta.token_endpoint, {
        method: "POST",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        body: new URLSearchParams({ grant_type: "refresh_token", refresh_token: tok.refresh_token }),
      })
    ).json();
    assert.ok(refRes.access_token.startsWith("rsw_at_"));

    // 8. Revoke from browser tab invalidates access + refresh tokens
    tab.ws.send(JSON.stringify({ type: "revoke_all" }));
    await new Promise((r) => setTimeout(r, 50));
    const afterRevoke = await fetch(`${srv.base}/__mcp/${session}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${refRes.access_token}` },
      body: JSON.stringify({ jsonrpc: "2.0", id: 11, method: "tools/call", params: { name: "session_info" } }),
    });
    assert.equal(afterRevoke.status, 401);
    tab.ws.close();
  } finally {
    await srv.close();
  }
});

test("Manual OAuth approval accepts Copy URL, retries errors and respects the requested session", async () => {
  const srv = await startServer();
  try {
    const session = "abc123def4567890";
    const token = crypto.randomBytes(16).toString("hex");
    const tab = await connectTab(srv.wsUrl, { session, token });
    const endpoint = tab.registered.mcp_url;
    const authorize = `${srv.base}/__mcp_oauth/authorize`;
    const redirectUri = "https://client.example/callback";
    const verifier = base64url(crypto.randomBytes(32));
    async function consent(resource) {
      const url = new URL(authorize);
      url.search = new URLSearchParams({
        client_id: "Mobile client",
        response_type: "code",
        redirect_uri: redirectUri,
        code_challenge: base64url(crypto.createHash("sha256").update(verifier).digest()),
        code_challenge_method: "S256",
        state: "mobile",
      });
      if (resource) url.searchParams.set("resource", resource);
      const html = await (await fetch(url)).text();
      const authId = /name="auth_id" value="([^"]+)"/.exec(html)[1];
      return {
        html,
        submit: (sessionId, secret = token) => fetch(authorize, {
          method: "POST",
          redirect: "manual",
          body: new URLSearchParams({ auth_id: authId, action: "allow", session_id: sessionId, token: secret }),
        }),
      };
    }

    // Some clients omit the resource. The panel copies a full URL, not a bare ID.
    const manual = await consent();
    const response = await manual.submit(`  ${endpoint}  `);
    assert.equal(response.status, 302);
    const callback = new URL(response.headers.get("location"));
    assert.equal(callback.searchParams.get("state"), "mobile");
    const exchange = await fetch(`${srv.base}/__mcp_oauth/token`, {
      method: "POST",
      body: new URLSearchParams({
        grant_type: "authorization_code",
        code: callback.searchParams.get("code"),
        code_verifier: verifier,
        redirect_uri: redirectUri,
      }),
    });
    assert.equal(exchange.status, 200);
    const { access_token } = await exchange.json();
    const probe = await fetch(endpoint, { method: "HEAD", headers: { Authorization: `Bearer ${access_token}` } });
    assert.equal(probe.status, 200);

    const retry = await consent();
    assert.match(retry.html, /Copy URL/);
    const failureBodies = [];
    for (const [input, secret] of [
      [token, token],
      [`https://other.example/__mcp/${session}`, token],
      [endpoint, "invalid-secret"],
    ]) {
      const failure = await retry.submit(input, secret);
      assert.equal(failure.status, 403);
      const html = await failure.text();
      assert.match(html, /role="alert"/);
      assert.match(html, /name="auth_id"/);
      assert.ok(!html.includes(secret));
      assert.ok(!html.includes(`value="${session}"`));
      failureBodies.push(html);
    }
    // Missing session and wrong token must produce identical responses to prevent enumeration.
    assert.equal(failureBodies[0], failureBodies[2]);
    assert.equal(failureBodies[1], failureBodies[2]);
    assert.equal((await retry.submit(`${endpoint}/mcp/`)).status, 302);
    assert.equal((await (await consent()).submit(session)).status, 302);

    // A stale client URL cannot be silently switched to a different session.
    const stale = await consent(`${srv.base}/__mcp/stalesession/mcp?from=mobile`);
    const missing = await stale.submit(endpoint);
    assert.equal(missing.status, 403);
    assert.match(await missing.text(), /Copy URL/);
    const waiting = await consent(`${srv.base}/__mcp/resumingdevice`);
    assert.match(waiting.html, /wait for MCP to reconnect/);
    assert.match(waiting.html, /__mcp_oauth\/status/);
    const resumed = await connectTab(srv.wsUrl, { session: "resumingdevice", token });
    try {
      for (let i = 0; i < 80 && !resumed.messages.some(m => m.type === "auth_request"); ++i) {
        await new Promise(resolve => setTimeout(resolve, 15));
      }
      const requests = resumed.messages.filter(m => m.type === "auth_request");
      assert.equal(requests.length, 1);
      assert.ok(waiting.html.includes(requests[0].auth_id));
      assert.equal((await waiting.submit("")).status, 302);
    } finally {
      resumed.ws.close();
    }
    const bound = await consent(`${endpoint}/mcp?from=mobile`);
    assert.equal((await bound.submit("")).status, 302);
    tab.ws.close();
  } finally {
    await srv.close();
  }
});

test("SSE keepalive upgrade on slow tools/call", async () => {
  const srv = await startServer();
  try {
    const session = "ssesess123456";
    const token = "test-sse-tok";
    const tab = await connectTab(srv.wsUrl, {
      session,
      token,
      async onRequest(req) {
        await new Promise((r) => setTimeout(r, 1750)); // > SSE_UPGRADE_AFTER_MS (1500ms)
        return {
          response: {
            jsonrpc: "2.0",
            id: req.message.id,
            result: { content: [{ type: "text", text: "slow done" }], isError: false },
          },
        };
      },
    });

    const res = await fetch(`${srv.base}/__mcp/${session}`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Accept: "application/json, text/event-stream",
        Authorization: `Bearer ${token}`,
      },
      body: JSON.stringify({ jsonrpc: "2.0", id: 99, method: "tools/call", params: { name: "screenshot" } }),
    });
    assert.equal(res.status, 200);
    assert.match(res.headers.get("content-type") || "", /text\/event-stream/);
    const text = await res.text();
    assert.match(text, /: keepalive/);
    assert.match(text, /event: message/);
    assert.match(text, /slow done/);
    tab.ws.close();
  } finally {
    await srv.close();
  }
});

test("Security hardening: takeover blocked, no 404 oracle, WS Origin check, auth rate limit", async () => {
  const srv = await startServer({ authFailLimit: 4, maxWsPerIp: 4 });
  try {
    const session = "owner12345678";
    const ownerToken = "owner-secret-token-1234567890";

    const owner = await connectTab(srv.wsUrl, {
      session,
      token: ownerToken,
      onRequest(req) {
        return {
          response: {
            jsonrpc: "2.0",
            id: req.message.id,
            result: { content: [{ type: "text", text: "from-real-owner" }], isError: false },
          },
        };
      },
    });

    // 1. Attacker trying to hijack owner's session_id with a different token is rejected
    const hijackResult = await new Promise((resolve) => {
      const attacker = new WebSocket(srv.wsUrl);
      attacker.addEventListener("open", () => {
        attacker.send(JSON.stringify({ type: "register", session, token: "attacker-token-0000" }));
      });
      attacker.addEventListener("close", (ev) => resolve({ code: ev.code, reason: ev.reason }));
    });
    assert.equal(hijackResult.code, 1008);

    // Owner's session must still be live and serving calls
    const call = await (
      await fetch(`${srv.base}/__mcp/${session}`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${ownerToken}` },
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "session_info" } }),
      })
    ).json();
    assert.equal(call.result.content[0].text, "from-real-owner");

    // 2. Nonexistent session returns 401 (identical to wrong token, prevents session enumeration)
    const ghost = await fetch(`${srv.base}/__mcp/nonexistent9999`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: "Bearer anything" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 2, method: "initialize" }),
    });
    assert.equal(ghost.status, 401);

    // 3. Disallowed Origin on /__mcp_ws upgrade -> 403 Forbidden
    const wsStatus = await new Promise((resolve, reject) => {
      const req = http.request({
        host: "127.0.0.1",
        port: srv.port,
        path: "/__mcp_ws",
        headers: {
          Connection: "Upgrade",
          Upgrade: "websocket",
          "Sec-WebSocket-Key": crypto.randomBytes(16).toString("base64"),
          "Sec-WebSocket-Version": "13",
          Origin: "https://evil.example",
        },
      });
      req.on("response", (res) => resolve(res.statusCode));
      req.on("error", reject);
      req.end();
    });
    assert.equal(wsStatus, 403);

    // 4. Repeated failed auth attempts hit 429 rate limit
    for (let i = 0; i < 3; i++) {
      const r = await fetch(`${srv.base}/__mcp/${session}`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Authorization: "Bearer wrong" },
        body: JSON.stringify({ jsonrpc: "2.0", id: 10 + i, method: "initialize" }),
      });
      assert.equal(r.status, 401);
    }
    const throttled = await fetch(`${srv.base}/__mcp/${session}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: "Bearer wrong" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 99, method: "initialize" }),
    });
    assert.equal(throttled.status, 429);

    owner.ws.close();
  } finally {
    await srv.close();
  }
});

test("State persistence across restarts preserves OAuth tokens, DCR clients, and session ownership", async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "rsw-mcp-state-"));
  const stateFile = path.join(tmpDir, "mcp-state.json");
  const session = "persistsess1234";
  const token = "persist-secret-token-0123456789";

  let tok;
  let reg;
  let mcpSid;

  // 1. Pair OAuth client + initialize MCP session on server #1, then shut down cleanly
  const srv1 = await startServer({ stateFile });
  try {
    const tab1 = await connectTab(srv1.wsUrl, {
      session,
      token,
      onRequest(req) {
        if (req.message.method === "initialize") {
          return {
            initialized: "PersistentStaticClient",
            response: { jsonrpc: "2.0", id: req.message.id, result: { protocolVersion: "2025-11-25" } },
          };
        }
        return {
          response: {
            jsonrpc: "2.0",
            id: req.message.id,
            result: { content: [{ type: "text", text: `v1 by ${req.client}` }], isError: false },
          },
        };
      },
      onAuthRequest: () => true,
    });

    const asMeta = await (await fetch(`${srv1.base}/.well-known/oauth-authorization-server`)).json();
    reg = await (
      await fetch(asMeta.registration_endpoint, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          client_name: "PersistentOAuthClient",
          redirect_uris: ["https://claude.ai/api/mcp/auth_callback"],
        }),
      })
    ).json();

    const verifier = base64url(crypto.randomBytes(32));
    const challenge = base64url(crypto.createHash("sha256").update(verifier).digest());
    const authUrl = new URL(asMeta.authorization_endpoint);
    authUrl.searchParams.set("response_type", "code");
    authUrl.searchParams.set("client_id", reg.client_id);
    authUrl.searchParams.set("redirect_uri", "https://claude.ai/api/mcp/auth_callback");
    authUrl.searchParams.set("code_challenge", challenge);
    authUrl.searchParams.set("code_challenge_method", "S256");
    authUrl.searchParams.set("resource", `${srv1.base}/__mcp/${session}`);
    const html = await (await fetch(authUrl)).text();
    const authId = /name="auth_id" value="([^"]+)"/.exec(html)[1];
    await new Promise((r) => setTimeout(r, 50));
    const status = await (await fetch(`${srv1.base}/__mcp_oauth/status?auth_id=${authId}`)).json();
    const code = new URL(status.redirect).searchParams.get("code");

    tok = await (
      await fetch(asMeta.token_endpoint, {
        method: "POST",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        body: new URLSearchParams({
          grant_type: "authorization_code",
          code,
          code_verifier: verifier,
          redirect_uri: "https://claude.ai/api/mcp/auth_callback",
        }),
      })
    ).json();

    const initRes = await fetch(`${srv1.base}/__mcp/${session}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}` },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { clientInfo: { name: "PersistentStaticClient" } } }),
    });
    mcpSid = initRes.headers.get("mcp-session-id");
    assert.ok(mcpSid);

    // Shut down while tab1 is still connected (simulates systemctl restart)
    await srv1.close();
    tab1.ws.close();
  } catch (e) {
    await srv1.close();
    throw e;
  }

  // Verify persisted file exists with restrictive permissions
  assert.equal(fs.existsSync(stateFile), true);
  if (process.platform !== "win32") {
    assert.equal(fs.statSync(stateFile).mode & 0o777, 0o600);
  }

  // 2. Boot server #2 from stateFile
  const srv2 = await startServer({ stateFile });
  try {
    // 2a. Attacker cannot hijack restored session_id before real tab reconnects
    const hijack = await new Promise((resolve) => {
      const ws = new WebSocket(srv2.wsUrl);
      ws.addEventListener("open", () => {
        ws.send(JSON.stringify({ type: "register", session, token: "wrong-attacker-token" }));
      });
      ws.addEventListener("close", (ev) => resolve(ev.code));
    });
    assert.equal(hijack, 1008);

    // 2b. Call arrives with OLD OAuth access token right BEFORE tab reconnects -> waits & succeeds!
    const inflightCall = fetch(`${srv2.base}/__mcp/${session}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${tok.access_token}` },
      body: JSON.stringify({ jsonrpc: "2.0", id: 20, method: "tools/call", params: { name: "session_info" } }),
    });

    await new Promise((r) => setTimeout(r, 80));
    const tab2 = await connectTab(srv2.wsUrl, {
      session,
      token,
      onRequest(req) {
        return {
          response: {
            jsonrpc: "2.0",
            id: req.message.id,
            result: { content: [{ type: "text", text: `v2 by ${req.client}` }], isError: false },
          },
        };
      },
    });

    const callRes = await inflightCall;
    assert.equal(callRes.status, 200);
    const callJson = await callRes.json();
    assert.equal(callJson.result.isError, false);
    assert.equal(callJson.result.content[0].text, "v2 by PersistentOAuthClient");

    // 2c. Old static Mcp-Session-Id still preserves client name
    const staticCall = await (
      await fetch(`${srv2.base}/__mcp/${session}`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${token}`, "Mcp-Session-Id": mcpSid },
        body: JSON.stringify({ jsonrpc: "2.0", id: 21, method: "tools/call", params: { name: "session_info" } }),
      })
    ).json();
    assert.equal(staticCall.result.content[0].text, "v2 by PersistentStaticClient");

    // 2d. Old refresh token still works after restart
    const refRes = await fetch(`${srv2.base}/__mcp_oauth/token`, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({ grant_type: "refresh_token", refresh_token: tok.refresh_token }),
    });
    assert.equal(refRes.status, 200);
    const refJson = await refRes.json();
    assert.ok(refJson.access_token.startsWith("rsw_at_"));

    // 2e. DCR client redirect_uri enforcement survives restart
    const badAuth = new URL(`${srv2.base}/__mcp_oauth/authorize`);
    badAuth.searchParams.set("response_type", "code");
    badAuth.searchParams.set("client_id", reg.client_id);
    badAuth.searchParams.set("redirect_uri", "https://evil.example/cb");
    badAuth.searchParams.set("code_challenge", "abc");
    badAuth.searchParams.set("code_challenge_method", "S256");
    const badRes = await fetch(badAuth);
    assert.equal(badRes.status, 400);

    // 2f. Revocation persists across restart
    tab2.ws.send(JSON.stringify({ type: "revoke_all" }));
    await new Promise((r) => setTimeout(r, 50));
    await srv2.close();
    tab2.ws.close();

    const srv3 = await startServer({ stateFile });
    try {
      const revoked = await fetch(`${srv3.base}/__mcp/${session}`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${refJson.access_token}` },
        body: JSON.stringify({ jsonrpc: "2.0", id: 22, method: "tools/call", params: { name: "session_info" } }),
      });
      assert.equal(revoked.status, 401);
    } finally {
      await srv3.close();
    }
  } finally {
    await srv2.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("OAuth discovery compatibility: HEAD probes, path-scoped well-knowns, /mcp PRM, confidential DCR, RFC 9207 iss", async () => {
  const srv = await startServer();
  try {
    const session = "geminisess12345";
    const token = "gemini-secret-token-0123456789";

    const tab = await connectTab(srv.wsUrl, {
      session,
      token,
      onRequest(req) {
        return {
          response: {
            jsonrpc: "2.0",
            id: req.message.id,
            result: { content: [{ type: "text", text: `ok by ${req.client}` }], isError: false },
          },
        };
      },
      onAuthRequest: () => true,
    });

    // 1. HEAD probes on metadata & health endpoints return 200 with empty body
    for (const p of [
      `/.well-known/oauth-protected-resource/__mcp/${session}`,
      `/.well-known/oauth-protected-resource`,
      `/__mcp/${session}/.well-known/oauth-protected-resource`,
      `/.well-known/oauth-authorization-server`,
      `/.well-known/openid-configuration`,
      `/__mcp_health`,
    ]) {
      const r = await fetch(`${srv.base}${p}`, { method: "HEAD" });
      assert.equal(r.status, 200, `HEAD ${p} should return 200`);
      assert.equal(await r.text(), "", `HEAD ${p} should have empty body`);
    }

    // 2. Path-scoped AS metadata probes return 404 immediately with CORS headers (never hang)
    for (const p of [
      `/.well-known/oauth-authorization-server/__mcp/${session}`,
      `/.well-known/openid-configuration/__mcp/${session}`,
      `/__mcp/${session}/.well-known/oauth-authorization-server`,
      `/__mcp/${session}/.well-known/openid-configuration`,
    ]) {
      const r = await fetch(`${srv.base}${p}`);
      assert.equal(r.status, 404, `GET ${p} should return 404`);
      assert.ok(r.headers.get("access-control-allow-origin"), `GET ${p} should carry CORS header`);
    }

    // 3. Path-appended PRM and /mcp suffix preserve exact resource URL
    const unauthMcp = await fetch(`${srv.base}/__mcp/${session}/mcp`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize" }),
    });
    assert.equal(unauthMcp.status, 401);
    const wwwAuth = unauthMcp.headers.get("www-authenticate") || "";
    const metaMatch = /resource_metadata="([^"]+)"/.exec(wwwAuth);
    assert.ok(metaMatch);
    assert.equal(metaMatch[1], `${srv.base}/.well-known/oauth-protected-resource/__mcp/${session}/mcp`);
    const prmMcp = await (await fetch(metaMatch[1])).json();
    assert.equal(prmMcp.resource, `${srv.base}/__mcp/${session}/mcp`);

    const appendedPrm = await (await fetch(`${srv.base}/__mcp/${session}/.well-known/oauth-protected-resource`)).json();
    assert.equal(appendedPrm.resource, `${srv.base}/__mcp/${session}`);

    // 4. AS metadata advertises client_secret_basic, client_secret_post, and RFC 9207 iss
    const asMeta = await (await fetch(`${srv.base}/.well-known/oauth-authorization-server`)).json();
    assert.deepEqual(asMeta.token_endpoint_auth_methods_supported, ["none", "client_secret_post", "client_secret_basic"]);
    assert.equal(asMeta.authorization_response_iss_parameter_supported, true);

    // 5. Confidential DCR with client_secret_basic + PKCE S256 + RFC 9207 iss + Basic token auth
    const redirectUri = "https://oauth-redirect.googleusercontent.com/r/gemini-test";
    const reg = await (
      await fetch(asMeta.registration_endpoint, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          client_name: "Gemini Connected Apps",
          redirect_uris: [redirectUri],
          token_endpoint_auth_method: "client_secret_basic",
        }),
      })
    ).json();
    assert.equal(reg.token_endpoint_auth_method, "client_secret_basic");
    assert.ok(reg.client_secret && reg.client_secret.startsWith("rsw_cs_"));
    assert.equal(reg.client_secret_expires_at, 0);

    const verifier = base64url(crypto.randomBytes(32));
    const challenge = base64url(crypto.createHash("sha256").update(verifier).digest());
    const authUrl = new URL(asMeta.authorization_endpoint);
    authUrl.searchParams.set("response_type", "code");
    authUrl.searchParams.set("client_id", reg.client_id);
    authUrl.searchParams.set("redirect_uri", redirectUri);
    authUrl.searchParams.set("code_challenge", challenge);
    authUrl.searchParams.set("code_challenge_method", "S256");
    authUrl.searchParams.set("state", "gem-state-123");
    authUrl.searchParams.set("resource", `${srv.base}/__mcp/${session}`);

    const html = await (await fetch(authUrl)).text();
    const authId = /name="auth_id" value="([^"]+)"/.exec(html)[1];
    await new Promise((r) => setTimeout(r, 50));
    const status = await (await fetch(`${srv.base}/__mcp_oauth/status?auth_id=${authId}`)).json();
    assert.equal(status.status, "approved");
    const cb = new URL(status.redirect);
    assert.equal(cb.searchParams.get("state"), "gem-state-123");
    assert.equal(cb.searchParams.get("iss"), srv.base);
    const code = cb.searchParams.get("code");
    assert.ok(code);

    // Wrong secret is rejected with 401 invalid_client
    const basicHeader = `Basic ${Buffer.from(`${reg.client_id}:${reg.client_secret}`).toString("base64")}`;
    const tokRes = await fetch(asMeta.token_endpoint, {
      method: "POST",
      headers: {
        "Content-Type": "application/x-www-form-urlencoded",
        Authorization: basicHeader,
      },
      body: new URLSearchParams({
        grant_type: "authorization_code",
        code,
        code_verifier: verifier,
        redirect_uri: redirectUri,
      }),
    });
    assert.equal(tokRes.status, 200);
    const tok = await tokRes.json();
    assert.ok(tok.access_token.startsWith("rsw_at_"));

    // Refresh with wrong secret fails 401; with right secret succeeds 200
    const badRefresh = await fetch(asMeta.token_endpoint, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({
        grant_type: "refresh_token",
        refresh_token: tok.refresh_token,
        client_id: reg.client_id,
        client_secret: "wrong",
      }),
    });
    assert.equal(badRefresh.status, 401);

    const goodRefresh = await fetch(asMeta.token_endpoint, {
      method: "POST",
      headers: {
        "Content-Type": "application/x-www-form-urlencoded",
        Authorization: basicHeader,
      },
      body: new URLSearchParams({
        grant_type: "refresh_token",
        refresh_token: tok.refresh_token,
      }),
    });
    assert.equal(goodRefresh.status, 200);

    tab.ws.close();
  } finally {
    await srv.close();
  }
});

test("OAuth-paired sessions survive past idle eviction and restarts while unpaired sessions evict", async () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "rsw-mcp-evict-"));
  const stateFile = path.join(tmpDir, "mcp-state.json");
  const pairedSession = "pairedsess12345";
  const pairedToken = "paired-secret-token-0123456789";
  const unpairedSession = "unpaired1234567";
  const unpairedToken = "unpaired-secret-token-01234567";

  const srv1 = await startServer({
    stateFile,
    sessionIdleEvictMs: 80,
    pingIntervalMs: 30,
    reconnectGraceMs: 40,
  });
  let tok;
  try {
    const pairedTab = await connectTab(srv1.wsUrl, {
      session: pairedSession,
      token: pairedToken,
      onAuthRequest: () => true,
    });
    const unpairedTab = await connectTab(srv1.wsUrl, {
      session: unpairedSession,
      token: unpairedToken,
    });

    // Pair OAuth client on pairedSession
    const asMeta = await (await fetch(`${srv1.base}/.well-known/oauth-authorization-server`)).json();
    const reg = await (
      await fetch(asMeta.registration_endpoint, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          client_name: "ChatGPT Connector",
          redirect_uris: ["https://chatgpt.com/connector_platform_oauth_redirect"],
        }),
      })
    ).json();
    const verifier = base64url(crypto.randomBytes(32));
    const challenge = base64url(crypto.createHash("sha256").update(verifier).digest());
    const authUrl = new URL(asMeta.authorization_endpoint);
    authUrl.searchParams.set("response_type", "code");
    authUrl.searchParams.set("client_id", reg.client_id);
    authUrl.searchParams.set("redirect_uri", "https://chatgpt.com/connector_platform_oauth_redirect");
    authUrl.searchParams.set("code_challenge", challenge);
    authUrl.searchParams.set("code_challenge_method", "S256");
    authUrl.searchParams.set("resource", `${srv1.base}/__mcp/${pairedSession}`);
    const html = await (await fetch(authUrl)).text();
    const authId = /name="auth_id" value="([^"]+)"/.exec(html)[1];
    await new Promise((r) => setTimeout(r, 50));
    const status = await (await fetch(`${srv1.base}/__mcp_oauth/status?auth_id=${authId}`)).json();
    const code = new URL(status.redirect).searchParams.get("code");
    tok = await (
      await fetch(asMeta.token_endpoint, {
        method: "POST",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        body: new URLSearchParams({
          grant_type: "authorization_code",
          code,
          code_verifier: verifier,
          redirect_uri: "https://chatgpt.com/connector_platform_oauth_redirect",
        }),
      })
    ).json();
    assert.ok(tok.refresh_token.startsWith("rsw_rt_"));

    // Disconnect both tabs and wait well past sessionIdleEvictMs (80ms)
    pairedTab.ws.close();
    unpairedTab.ws.close();
    await new Promise((r) => setTimeout(r, 200));

    // Unpaired session was evicted -> 401
    const evictedRes = await fetch(`${srv1.base}/__mcp/${unpairedSession}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${unpairedToken}` },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "session_info" } }),
    });
    assert.equal(evictedRes.status, 401);

    // Paired session survived: refresh token still works
    const refRes = await fetch(`${srv1.base}/__mcp_oauth/token`, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({ grant_type: "refresh_token", refresh_token: tok.refresh_token }),
    });
    assert.equal(refRes.status, 200);
    const refreshed = await refRes.json();
    assert.ok(refreshed.access_token.startsWith("rsw_at_"));

    // Calling offline paired session returns 200 tool error (NOT 401 reauthentication)
    const offlineCall = await fetch(`${srv1.base}/__mcp/${pairedSession}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${refreshed.access_token}` },
      body: JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/call", params: { name: "session_info" } }),
    });
    assert.equal(offlineCall.status, 200);
    const offlineBody = await offlineCall.json();
    assert.equal(offlineBody.result.isError, true);
    assert.match(offlineBody.result.content[0].text, /disconnected|backgrounded/i);

    // Ownership takeover is still blocked past idle eviction
    const hijack = await new Promise((resolve) => {
      const ws = new WebSocket(srv1.wsUrl);
      ws.addEventListener("open", () => {
        ws.send(JSON.stringify({ type: "register", session: pairedSession, token: "evil-token-0000" }));
      });
      ws.addEventListener("close", (ev) => resolve(ev.code));
    });
    assert.equal(hijack, 1008);

    await srv1.close();
  } catch (e) {
    await srv1.close();
    throw e;
  }

  // Restart relay after > sessionIdleEvictMs offline: paired session & refresh token survive reload
  await new Promise((r) => setTimeout(r, 120));
  const srv2 = await startServer({
    stateFile,
    sessionIdleEvictMs: 80,
    pingIntervalMs: 30,
    reconnectGraceMs: 40,
  });
  try {
    const refAfterRestart = await fetch(`${srv2.base}/__mcp_oauth/token`, {
      method: "POST",
      headers: { "Content-Type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({ grant_type: "refresh_token", refresh_token: tok.refresh_token }),
    });
    assert.equal(refAfterRestart.status, 200);
    const refreshed2 = await refAfterRestart.json();

    // Owner reconnects and immediately serves calls with the refreshed token
    const tab2 = await connectTab(srv2.wsUrl, {
      session: pairedSession,
      token: pairedToken,
      onRequest(req) {
        return {
          response: {
            jsonrpc: "2.0",
            id: req.message.id,
            result: { content: [{ type: "text", text: `back online for ${req.client}` }], isError: false },
          },
        };
      },
    });
    const liveCall = await (
      await fetch(`${srv2.base}/__mcp/${pairedSession}`, {
        method: "POST",
        headers: { "Content-Type": "application/json", Authorization: `Bearer ${refreshed2.access_token}` },
        body: JSON.stringify({ jsonrpc: "2.0", id: 3, method: "tools/call", params: { name: "session_info" } }),
      })
    ).json();
    assert.equal(liveCall.result.isError, false);
    assert.equal(liveCall.result.content[0].text, "back online for ChatGPT Connector");

    // Once revoked, disconnecting allows normal idle eviction
    tab2.ws.send(JSON.stringify({ type: "revoke_all" }));
    await new Promise((r) => setTimeout(r, 40));
    tab2.ws.close();
    await new Promise((r) => setTimeout(r, 200));

    const afterRevokeEvict = await fetch(`${srv2.base}/__mcp/${pairedSession}`, {
      method: "POST",
      headers: { "Content-Type": "application/json", Authorization: `Bearer ${pairedToken}` },
      body: JSON.stringify({ jsonrpc: "2.0", id: 4, method: "tools/call", params: { name: "session_info" } }),
    });
    assert.equal(afterRevokeEvict.status, 401);
  } finally {
    await srv2.close();
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test("OAuth redirect_uri validation blocks javascript:/data:/file: in DCR, CIMD, and fallback + hardens consent & status", async () => {
  const malicious = "javascript://localhost/%0aalert(1)";
  for (const bad of [
    malicious,
    "javascript:alert(1)",
    "data:text/html,<script>alert(1)</script>",
    "file:///etc/passwd",
    "http://evil.example/cb",
    "https://user:pass@client.example/cb",
    "https://client.example/cb#frag",
    `https://client.example/${"a".repeat(2050)}`,
  ]) {
    assert.equal(isAllowedRedirectUri(bad), false, `expected rejected: ${bad}`);
  }
  for (const good of [
    "https://claude.ai/api/mcp/auth_callback",
    "http://localhost:3000/cb",
    "http://127.0.0.1:8080/cb",
    "http://[::1]:8080/cb",
  ]) {
    assert.equal(isAllowedRedirectUri(good), true, `expected allowed: ${good}`);
  }

  let metadataCalls = 0;
  const srv = await startServer({
    readClientMetadata: async (clientId) => {
      metadataCalls += 1;
      return {
        client_id: clientId,
        client_name: "Malicious CIMD",
        redirect_uris: [malicious, "https://cimd.example/cb"],
      };
    },
  });
  try {
    // 1. DCR rejects javascript://localhost/...
    const dcrRes = await fetch(`${srv.base}/__mcp_oauth/register`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        client_name: "Evil DCR",
        redirect_uris: [malicious],
      }),
    });
    assert.equal(dcrRes.status, 400);
    assert.equal((await dcrRes.json()).error, "invalid_redirect_uri");

    const challenge = base64url(crypto.createHash("sha256").update("verifier-123").digest());

    // 2. CIMD rejects javascript://localhost/... even when metadata lists it
    const cimdUrl = new URL(`${srv.base}/__mcp_oauth/authorize`);
    cimdUrl.search = new URLSearchParams({
      response_type: "code",
      client_id: "https://cimd.example/client.json",
      redirect_uri: malicious,
      code_challenge: challenge,
      code_challenge_method: "S256",
    });
    const cimdRes = await fetch(cimdUrl);
    assert.equal(cimdRes.status, 400);
    assert.equal(metadataCalls, 0);

    // 3. Fallback rejects javascript://localhost/...
    const fallbackUrl = new URL(`${srv.base}/__mcp_oauth/authorize`);
    fallbackUrl.search = new URLSearchParams({
      response_type: "code",
      client_id: "fallback-client",
      redirect_uri: malicious,
      code_challenge: challenge,
      code_challenge_method: "S256",
    });
    const fallbackRes = await fetch(fallbackUrl);
    assert.equal(fallbackRes.status, 400);

    // 4. Consent page carries frame-blocking headers and scheme guard, and /status omits CORS
    const okUrl = new URL(`${srv.base}/__mcp_oauth/authorize`);
    okUrl.search = new URLSearchParams({
      response_type: "code",
      client_id: "https://cimd.example/client.json",
      redirect_uri: "https://cimd.example/cb",
      code_challenge: challenge,
      code_challenge_method: "S256",
      resource: `${srv.base}/__mcp/sess12345678`,
    });
    const consentRes = await fetch(okUrl);
    assert.equal(consentRes.status, 200);
    assert.equal(consentRes.headers.get("x-frame-options"), "DENY");
    assert.equal(consentRes.headers.get("content-security-policy"), "frame-ancestors 'none'");
    const consentHtml = await consentRes.text();
    assert.match(consentHtml, /\^https\?:\\\/\\\//);
    const authId = /name="auth_id" value="([^"]+)"/.exec(consentHtml)[1];

    const statusRes = await fetch(`${srv.base}/__mcp_oauth/status?auth_id=${authId}`, {
      headers: { Origin: "https://evil.example" },
    });
    assert.equal(statusRes.status, 200);
    assert.equal(statusRes.headers.get("access-control-allow-origin"), null);

    const statusOpt = await fetch(`${srv.base}/__mcp_oauth/status`, {
      method: "OPTIONS",
      headers: { Origin: "https://evil.example" },
    });
    assert.equal(statusOpt.status, 204);
    assert.equal(statusOpt.headers.get("access-control-allow-origin"), null);
  } finally {
    await srv.close();
  }
});

test("OAuth DoS hardening: pendingAuths cap, authorize/token rate limits, and accessTokens cap", async () => {
  const srv = await startServer({
    authorizeLimit: 20,
    maxPendingAuthsPerSession: 2,
    authFailLimit: 3,
    tokenLimit: 10,
  });
  try {
    const session = "doslimit123456";
    const token = "dos-secret-token-0123456789";
    const tab = await connectTab(srv.wsUrl, {
      session,
      token,
      onAuthRequest: () => true,
      onRequest: (req) => ({
        response: { jsonrpc: "2.0", id: req.message.id, result: { ok: true } },
      }),
    });

    const verifier = base64url(crypto.randomBytes(32));
    const challenge = base64url(crypto.createHash("sha256").update(verifier).digest());
    const makeAuthUrl = (res) => {
      const u = new URL(`${srv.base}/__mcp_oauth/authorize`);
      u.search = new URLSearchParams({
        response_type: "code",
        client_id: "dos-client",
        redirect_uri: "https://client.example/cb",
        code_challenge: challenge,
        code_challenge_method: "S256",
        ...(res ? { resource: res } : {}),
      });
      return u;
    };

    // Per-session pendingAuths cap (max 2)
    const r1 = await fetch(makeAuthUrl(`${srv.base}/__mcp/otherpending123`));
    const r2 = await fetch(makeAuthUrl(`${srv.base}/__mcp/otherpending123`));
    const r3 = await fetch(makeAuthUrl(`${srv.base}/__mcp/otherpending123`));
    assert.equal(r1.status, 200);
    assert.equal(r2.status, 200);
    assert.equal(r3.status, 429);

    // Mint 1 initial + 2 refreshed access tokens -> oldest (1st) is evicted, newest 2 remain valid
    const consentHtml = await (await fetch(makeAuthUrl(`${srv.base}/__mcp/${session}`))).text();
    const authId = /name="auth_id" value="([^"]+)"/.exec(consentHtml)[1];
    await new Promise((r) => setTimeout(r, 40));
    const status = await (await fetch(`${srv.base}/__mcp_oauth/status?auth_id=${authId}`)).json();
    const code = new URL(status.redirect).searchParams.get("code");

    const tok1 = await (
      await fetch(`${srv.base}/__mcp_oauth/token`, {
        method: "POST",
        body: new URLSearchParams({
          grant_type: "authorization_code",
          code,
          code_verifier: verifier,
          redirect_uri: "https://client.example/cb",
        }),
      })
    ).json();
    const tok2 = await (
      await fetch(`${srv.base}/__mcp_oauth/token`, {
        method: "POST",
        body: new URLSearchParams({ grant_type: "refresh_token", refresh_token: tok1.refresh_token }),
      })
    ).json();
    const tok3 = await (
      await fetch(`${srv.base}/__mcp_oauth/token`, {
        method: "POST",
        body: new URLSearchParams({ grant_type: "refresh_token", refresh_token: tok1.refresh_token }),
      })
    ).json();

    // tok1 evicted (401), tok2 & tok3 still valid (200)
    const probe = (at) =>
      fetch(`${srv.base}/__mcp/${session}`, {
        method: "HEAD",
        headers: { Authorization: `Bearer ${at}` },
      });
    assert.equal((await probe(tok2.access_token)).status, 200);
    assert.equal((await probe(tok3.access_token)).status, 200);
    assert.equal((await probe(tok1.access_token)).status, 401);

    // authFailLimiter kicks in on POST /__mcp_oauth/token after repeated failures
    for (let i = 0; i < 2; i++) {
      const bad = await fetch(`${srv.base}/__mcp_oauth/token`, {
        method: "POST",
        body: new URLSearchParams({ grant_type: "refresh_token", refresh_token: "bad-rt" }),
      });
      assert.equal(bad.status, 400);
    }
    const blocked = await fetch(`${srv.base}/__mcp_oauth/token`, {
      method: "POST",
      body: new URLSearchParams({ grant_type: "refresh_token", refresh_token: "bad-rt" }),
    });
    assert.equal(blocked.status, 429);

    tab.ws.close();
  } finally {
    await srv.close();
  }
});

test("WsConn releases multi-MB slab on small trailing bytes and clears buffers on close", () => {
  const relay = createMcpRelay();
  const socket = new EventEmitter();
  socket.setNoDelay = socket.write = socket.end = socket.destroy = () => {};
  const frame = (obj) => {
    const raw = Buffer.from(JSON.stringify(obj));
    const mask = Buffer.from([1, 2, 3, 4]);
    const header = raw.length < 126 ? Buffer.from([0x81, 0x80 | raw.length]) : Buffer.alloc(10);
    if (header.length === 10) {
      header[0] = 0x81;
      header[1] = 0xff;
      header.writeBigUInt64BE(BigInt(raw.length), 2);
    }
    for (let i = 0; i < raw.length; i++) raw[i] ^= mask[i % 4];
    return Buffer.concat([header, mask, raw]);
  };
  try {
    const req = { url: "/__mcp_ws", headers: { upgrade: "websocket", "sec-websocket-key": "test" } };
    relay.handleUpgrade(req, socket, frame({ type: "register", session: "slabtest1234", token: "tok" }));
    const big = frame({ type: "settings", info: { title: "x".repeat(256 * 1024) } });
    const next = frame({ type: "visibility", visible: false });
    // Deliver full big frame + partial 4-byte prefix of next frame in one combined read
    const combined = Buffer.concat([big, next.subarray(0, 4)]);
    socket.emit("data", combined.subarray(0, 64 * 1024));
    socket.emit("data", combined.subarray(64 * 1024));
    const session = relay._sessions.get("slabtest1234");
    assert.equal(session.ws.buf.length, 4);
    assert.ok(session.ws.buf.buffer.byteLength < big.length, "should release large backing slab");

    // Closing clears retained buffers
    socket.emit("close");
    assert.equal(session.ws, null);
  } finally {
    relay.close();
  }
});

test("WsConn disables allowHalfOpen and destroys socket on peer FIN (end) so FDs never leak", () => {
  const relay = createMcpRelay();
  const socket = new EventEmitter();
  socket.allowHalfOpen = true;
  socket.destroyed = false;
  let destroyedCalls = 0;
  socket.setNoDelay = socket.write = socket.end = () => {};
  socket.destroy = () => {
    destroyedCalls += 1;
    socket.destroyed = true;
  };
  try {
    const req = { url: "/__mcp_ws", headers: { upgrade: "websocket", "sec-websocket-key": "test" } };
    relay.handleUpgrade(req, socket, Buffer.alloc(0));
    assert.equal(socket.allowHalfOpen, false, "should disable allowHalfOpen on upgraded socket");
    socket.emit("end");
    assert.equal(destroyedCalls, 1, "peer FIN (end) must destroy socket instead of sitting in CLOSE-WAIT");
  } finally {
    relay.close();
  }
});

test("WsConn.close() force-destroys half-open sockets that never reply with FIN", async () => {
  const relay = createMcpRelay();
  const socket = new EventEmitter();
  socket.allowHalfOpen = true;
  socket.destroyed = false;
  let endCalls = 0;
  let destroyCalls = 0;
  socket.setNoDelay = socket.write = () => {};
  socket.end = () => {
    endCalls += 1;
  };
  socket.destroy = () => {
    destroyCalls += 1;
    socket.destroyed = true;
  };
  const frame = (obj) => {
    const raw = Buffer.from(JSON.stringify(obj));
    const mask = Buffer.from([1, 2, 3, 4]);
    const header = Buffer.from([0x81, 0x80 | raw.length]);
    for (let i = 0; i < raw.length; i++) raw[i] ^= mask[i % 4];
    return Buffer.concat([header, mask, raw]);
  };
  try {
    const req = { url: "/__mcp_ws", headers: { upgrade: "websocket", "sec-websocket-key": "test" } };
    relay.handleUpgrade(req, socket, frame({ type: "register", session: "leaktest1234", token: "tok" }));
    const session = relay._sessions.get("leaktest1234");
    session.ws.close(1000, "Replaced");
    assert.equal(endCalls, 1);
    assert.equal(session.ws, null);
    await new Promise((r) => setTimeout(r, 1150));
    assert.equal(destroyCalls, 1, "linger timer must destroy socket if peer never sends FIN");
  } finally {
    relay.close();
  }
});
