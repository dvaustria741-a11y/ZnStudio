import assert from "node:assert/strict";
import test from "node:test";
import { handleRequest } from "../src/worker.js";

const ENV = {
  ALLOWED_ORIGINS: "https://web.rustudio.org,https://rustudio.org",
};

test("healthcheck returns 200 ok", async () => {
  const res = await handleRequest(new Request("https://web.rustudio.org/__rbx_health"), ENV);
  assert.equal(res.status, 200);
  assert.equal(await res.text(), "ok\n");
});

test("rejects disallowed target hosts", async () => {
  const res = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/evil.example.com/secret"),
    ENV
  );
  assert.equal(res.status, 403);
});

test("rejects bare apex or spoofed roblox hostnames", async () => {
  for (const bad of ["roblox.com", "notroblox.com", "roblox.com.evil.org"]) {
    const res = await handleRequest(
      new Request(`https://web.rustudio.org/__rbx/${bad}/test`),
      ENV
    );
    assert.equal(res.status, 403, `expected 403 for ${bad}`);
  }
});

test("rejects untrusted browser Origin", async () => {
  const res = await handleRequest(
    new Request("https://proxy.rustudio.org/__rbx/users.roblox.com/v1/users/1", {
      headers: { Origin: "https://evil.example" },
    }),
    ENV
  );
  assert.equal(res.status, 403);
});

test("rejects browser navigation and active resource loads before contacting upstream", async () => {
  for (const headers of [
    { "Sec-Fetch-Mode": "navigate", "Sec-Fetch-Site": "none" },
    { "Sec-Fetch-Dest": "iframe", "Sec-Fetch-Site": "same-site" },
    { "Sec-Fetch-Dest": "script", "Sec-Fetch-Site": "same-origin" },
    { "Sec-Fetch-Dest": "serviceworker" },
  ]) {
    const req = new Request("https://web.rustudio.org/__rbx/c0.rbxcdn.com/asset", { headers });
    const res = await handleRequest(req, ENV, () => assert.fail("unexpected upstream request"));
    assert.equal(res.status, 403);
  }
});

test("proxy serves data only, including without Fetch Metadata and on auth passthrough", async () => {
  for (const [path, type, expected, env] of [
    ["roblox-gen.s3.us-east-1.amazonaws.com/file?X-Amz-Signature=test", "text/html; charset=utf-8", "application/octet-stream", ENV],
    ["c0.rbxcdn.com/file", "image/svg+xml", "application/octet-stream", ENV],
    ["auth.roblox.com/file", "text/html", "application/octet-stream", { ...ENV, PASSTHROUGH_AUTH_HOST: "web.rustudio.org" }],
    ["users.roblox.com/file", "application/json; charset=utf-8", "application/json; charset=utf-8", ENV],
    ["c0.rbxcdn.com/image", "image/png", "image/png", ENV],
  ]) {
    const req = new Request("https://web.rustudio.org/__rbx/" + path);
    const res = await handleRequest(req, env, async () => new Response("bytes", {
      headers: { "Content-Type": type, "Content-Disposition": "inline" },
    }));
    assert.equal(res.status, 200);
    assert.equal(res.headers.get("Content-Type"), expected);
    assert.equal(res.headers.get("Content-Disposition"), "attachment");
    assert.equal(res.headers.get("X-Content-Type-Options"), "nosniff");
    assert.equal(res.headers.get("Content-Security-Policy"), "sandbox; default-src 'none'; frame-ancestors 'none'");
    assert.equal(await res.text(), "bytes");
  }
});

test("allows CORS preflight for allowed origin", async () => {
  const res = await handleRequest(
    new Request("https://proxy.rustudio.org/__rbx/users.roblox.com/v1/users/1", {
      method: "OPTIONS",
      headers: { Origin: "https://web.rustudio.org" },
    }),
    ENV
  );
  assert.equal(res.status, 204);
  assert.equal(res.headers.get("Access-Control-Allow-Origin"), "https://web.rustudio.org");
  assert.match(res.headers.get("Access-Control-Expose-Headers") || "", /x-rbx-set-cookie/);
});

test("forwards cookie, csrf, query string, and extracts .ROBLOSECURITY", async () => {
  let seenUrl = null;
  let seenInit = null;

  const mockFetch = async (targetUrl, init) => {
    seenUrl = targetUrl;
    seenInit = init;
    const headers = new Headers({
      "content-type": "application/json",
      "x-csrf-token": "next-csrf",
      "rblx-challenge-id": "chal-123",
    });
    headers.append("set-cookie", ".ROBLOSECURITY=_|WARNING:secret-token; Path=/; HttpOnly");
    return new Response(JSON.stringify({ ok: true }), { status: 200, headers });
  };

  const req = new Request(
    "https://web.rustudio.org/__rbx/auth.roblox.com/v2/login?foo=bar",
    {
      method: "POST",
      headers: {
        Origin: "https://web.rustudio.org",
        "Content-Type": "application/json",
        "x-csrf-token": "old-csrf",
        "x-rbx-cookie": "  existing-cookie  ",
      },
      body: JSON.stringify({ hello: "world" }),
    }
  );

  const res = await handleRequest(req, ENV, mockFetch);

  assert.equal(seenUrl, "https://auth.roblox.com/v2/login?foo=bar");
  assert.equal(seenInit.method, "POST");
  assert.equal(seenInit.headers.get("User-Agent"), "Roblox/WinInet");
  assert.equal(seenInit.headers.get("Cookie"), ".ROBLOSECURITY=existing-cookie");
  assert.equal(seenInit.headers.get("x-csrf-token"), "old-csrf");
  assert.equal(seenInit.cf, undefined);

  assert.equal(res.status, 200);
  assert.equal(res.headers.get("Cache-Control"), "no-store");
  assert.equal(res.headers.get("x-csrf-token"), "next-csrf");
  assert.equal(res.headers.get("rblx-challenge-id"), "chal-123");
  assert.equal(res.headers.get("x-rbx-set-cookie"), "_|WARNING:secret-token");
  assert.deepEqual(await res.json(), { ok: true });
});

test("enables edge caching only for unauthenticated GETs to rbxcdn.com", async () => {
  let seenInit = null;
  const mockFetch = async (_url, init) => {
    seenInit = init;
    return new Response("mesh-bytes", {
      status: 200,
      headers: { "content-type": "application/octet-stream" },
    });
  };

  const req = new Request("https://web.rustudio.org/__rbx/c0.rbxcdn.com/abcdef123456");
  const res = await handleRequest(req, ENV, mockFetch);

  assert.equal(res.status, 200);
  assert.equal(seenInit.cf?.cacheEverything, true);
  assert.equal(res.headers.get("Cache-Control"), "public, max-age=86400");
});

test("caches public read-only Roblox API GETs but never authenticated ones", async () => {
  let seenInit = null;
  const mockFetch = async (_url, init) => {
    seenInit = init;
    return new Response("{}", {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  };

  const pubRes = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/develop.roblox.com/v1/gametemplates"),
    ENV,
    mockFetch
  );
  assert.equal(pubRes.status, 200);
  assert.equal(seenInit.cf?.cacheTtl, 3600);
  assert.equal(pubRes.headers.get("Cache-Control"), "public, max-age=3600");

  const authRes = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/develop.roblox.com/v1/gametemplates", {
      headers: { "x-rbx-cookie": "secret" },
    }),
    ENV,
    mockFetch
  );
  assert.equal(authRes.status, 200);
  assert.equal(seenInit.cf, undefined);
  assert.equal(authRes.headers.get("Cache-Control"), "no-store");

  const cdRes = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/contentdelivery.roblox.com/v1/content/abc?sig=1"),
    ENV,
    mockFetch
  );
  assert.equal(cdRes.status, 200);
  assert.equal(seenInit.cf?.cacheTtl, 86400);
  assert.equal(cdRes.headers.get("Cache-Control"), "public, max-age=86400");

  const adPubRes = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/assetdelivery.roblox.com/v2/assetId/1818"),
    ENV,
    mockFetch
  );
  assert.equal(adPubRes.status, 200);
  assert.equal(seenInit.cf?.cacheTtl, 300);
  assert.equal(adPubRes.headers.get("Cache-Control"), "public, max-age=300");

  const adAuthRes = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/assetdelivery.roblox.com/v2/assetId/1818", {
      headers: { "x-rbx-cookie": "secret" },
    }),
    ENV,
    mockFetch
  );
  assert.equal(adAuthRes.status, 200);
  assert.equal(seenInit.cf, undefined);
  assert.equal(adAuthRes.headers.get("Cache-Control"), "no-store");
});

test("forwards Studio UA and DataStore / Team Create headers", async () => {
  let seenInit = null;
  const mockFetch = async (_url, init) => {
    seenInit = init;
    return new Response("{}", {
      status: 200,
      headers: {
        "content-type": "application/json",
        etag: '"v1"',
        "roblox-object-version-id": "ver-42",
      },
    });
  };

  const req = new Request(
    "https://web.rustudio.org/__rbx/gamepersistence.roblox.com/v2/persistence/1/datastores",
    {
      method: "POST",
      headers: {
        Origin: "https://web.rustudio.org",
        "x-rbx-cookie": "cookie-123",
        "roblox-place-id": "12345",
        "roblox-universe-id": "67890",
        "roblox-object-attributes": "{}",
      },
      body: "{}",
    }
  );
  const res = await handleRequest(req, ENV, mockFetch);

  assert.equal(seenInit.headers.get("User-Agent"), "RobloxStudio/WinInet");
  assert.equal(seenInit.headers.get("roblox-place-id"), "12345");
  assert.equal(seenInit.headers.get("roblox-universe-id"), "67890");
  assert.equal(seenInit.headers.get("roblox-object-attributes"), "{}");
  assert.equal(res.headers.get("etag"), '"v1"');
  assert.equal(res.headers.get("roblox-object-version-id"), "ver-42");
});

test("passes auth-token-service, auth.roblox.com, and authenticated requests through to static-IP origin when configured", async () => {
  const seen = [];
  const mockFetch = async (arg, init) => {
    seen.push({ isRequest: arg instanceof Request, url: arg instanceof Request ? arg.url : arg, init });
    return new Response("origin-ok", { status: 200 });
  };
  const env = { ...ENV, PASSTHROUGH_AUTH_HOST: "web.rustudio.org" };

  // Quick Login create -> passed through directly as original Request
  await handleRequest(
    new Request("https://web.rustudio.org/__rbx/apis.roblox.com/auth-token-service/v1/login/create", {
      method: "POST",
      headers: { Origin: "https://web.rustudio.org" },
      body: "{}",
    }),
    env,
    mockFetch
  );
  // Authenticated API call -> passed through to origin
  await handleRequest(
    new Request("https://web.rustudio.org/__rbx/users.roblox.com/v1/users/authenticated", {
      headers: { Origin: "https://web.rustudio.org", "x-rbx-cookie": "secret" },
    }),
    env,
    mockFetch
  );
  // Unauthenticated CDN asset -> still handled by Worker with edge caching
  await handleRequest(
    new Request("https://web.rustudio.org/__rbx/c0.rbxcdn.com/abcdef"),
    env,
    mockFetch
  );

  assert.equal(seen[0].isRequest, true);
  assert.equal(seen[1].isRequest, true);
  assert.equal(seen[2].isRequest, false);
  assert.equal(seen[2].url, "https://c0.rbxcdn.com/abcdef");
  assert.equal(seen[2].init.cf?.cacheEverything, true);
});

test("rbx_ws rejects non-realtime hosts and missing Upgrade header", async () => {
  const badHost = await handleRequest(
    new Request("https://web.rustudio.org/__rbx_ws/apis.roblox.com/userhub", {
      headers: { Origin: "https://web.rustudio.org", Upgrade: "websocket" },
    }),
    ENV
  );
  assert.equal(badHost.status, 403);

  const noUpgrade = await handleRequest(
    new Request("https://web.rustudio.org/__rbx_ws/realtime-signalr.roblox.com/userhub", {
      headers: { Origin: "https://web.rustudio.org" },
    }),
    ENV
  );
  assert.equal(noUpgrade.status, 426);
});

test("rbx_ws passes realtime upgrade through when PASSTHROUGH_AUTH_HOST matches", async () => {
  const env = { ...ENV, PASSTHROUGH_AUTH_HOST: "web.rustudio.org" };
  let forwarded = false;
  const mockFetch = async (input) => {
    forwarded = input instanceof Request;
    return new Response("ok", { status: 200 });
  };
  await handleRequest(
    new Request("https://web.rustudio.org/__rbx_ws/realtime-signalr.roblox.com/userhub?id=abc", {
      headers: { Origin: "https://web.rustudio.org", Upgrade: "websocket" },
    }),
    env,
    mockFetch
  );
  assert.equal(forwarded, true);
});

test("buffers JSON POST bodies into ArrayBuffer before forwarding upstream", async () => {
  let seenBody = null;
  const mockFetch = async (_url, init) => {
    seenBody = init.body;
    return new Response("{}", {
      status: 200,
      headers: { "content-type": "application/json" },
    });
  };

  const payload = JSON.stringify({ threadId: "t1", messages: [{ role: "user", content: [] }] });
  const req = new Request(
    "https://web.rustudio.org/__rbx/apis.roblox.com/studio-assistant/v1/conversation",
    {
      method: "POST",
      headers: {
        Origin: "https://web.rustudio.org",
        "Content-Type": "application/json",
        "x-rbx-cookie": "tok",
        "x-csrf-token": "csrf1",
      },
      body: payload,
    }
  );
  const res = await handleRequest(req, ENV, mockFetch);
  assert.equal(res.status, 200);
  assert.equal(seenBody instanceof ArrayBuffer, true);
  assert.equal(new TextDecoder().decode(seenBody), payload);
});

test("allows unauthenticated presigned S3 GETs (stripping cookies) and rejects unsigned or POST S3", async () => {
  let seenCookie = null;
  const mockFetch = async (_url, init) => {
    seenCookie = init.headers.get("Cookie");
    return new Response("local m = {}", { status: 200 });
  };

  const ok = await handleRequest(
    new Request(
      "https://web.rustudio.org/__rbx/roblox-gen.s3.us-east-1.amazonaws.com/out.luau?X-Amz-Signature=deadbeef",
      {
        headers: { Origin: "https://web.rustudio.org", "x-rbx-cookie": "should-never-leak" },
      }
    ),
    ENV,
    mockFetch
  );
  assert.equal(ok.status, 200);
  assert.equal(seenCookie, null);

  const unsigned = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/roblox-gen.s3.us-east-1.amazonaws.com/out.luau", {
      headers: { Origin: "https://web.rustudio.org" },
    }),
    ENV,
    mockFetch
  );
  assert.equal(unsigned.status, 403);

  const postS3 = await handleRequest(
    new Request(
      "https://web.rustudio.org/__rbx/roblox-gen.s3.us-east-1.amazonaws.com/out.luau?X-Amz-Signature=deadbeef",
      {
        method: "POST",
        headers: { Origin: "https://web.rustudio.org" },
        body: "nope",
      }
    ),
    ENV,
    mockFetch
  );
  assert.equal(postS3.status, 403);

  for (const badS3 of [
    "roblox-gen.s3-website-us-east-1.amazonaws.com",
    "roblox-gen.s3-control.us-east-1.amazonaws.com",
    "roblox-gen.s3-accesspoint.us-east-1.amazonaws.com",
  ]) {
    const res = await handleRequest(
      new Request(`https://web.rustudio.org/__rbx/${badS3}/out.luau?X-Amz-Signature=deadbeef`, {
        headers: { Origin: "https://web.rustudio.org" },
      }),
      ENV,
      mockFetch
    );
    assert.equal(res.status, 403, `expected 403 for ${badS3}`);
  }
});

test("validates every manual redirect hop and strips credentials when leaving roblox.com", async () => {
  // 1. Valid redirect from *.roblox.com -> *.rbxcdn.com strips Cookie and x-csrf-token
  const seenHops = [];
  const res = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/assetdelivery.roblox.com/v1/asset/?id=123", {
      headers: {
        Origin: "https://web.rustudio.org",
        "x-rbx-cookie": "secret-cookie",
        "x-csrf-token": "csrf-1",
      },
    }),
    ENV,
    async (targetUrl, init) => {
      assert.equal(init.redirect, "manual");
      seenHops.push({
        url: targetUrl,
        cookie: init.headers.get("Cookie"),
        csrf: init.headers.get("x-csrf-token"),
      });
      if (seenHops.length === 1) {
        return new Response(null, {
          status: 302,
          headers: { Location: "https://c0.rbxcdn.com/asset-hash" },
        });
      }
      return new Response("asset-bytes", { status: 200 });
    }
  );
  assert.equal(res.status, 200);
  assert.equal(await res.text(), "asset-bytes");
  assert.equal(seenHops.length, 2);
  assert.equal(seenHops[0].cookie, ".ROBLOSECURITY=secret-cookie");
  assert.equal(seenHops[0].csrf, "csrf-1");
  assert.equal(seenHops[1].url, "https://c0.rbxcdn.com/asset-hash");
  assert.equal(seenHops[1].cookie, null);
  assert.equal(seenHops[1].csrf, null);

  // 2. Redirect to non-allowed host is blocked with 403
  let calls = 0;
  const blockedHost = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/assetdelivery.roblox.com/v1/asset/?id=123"),
    ENV,
    async () => {
      calls += 1;
      return new Response(null, {
        status: 302,
        headers: { Location: "https://169.254.169.254/latest/meta-data/" },
      });
    }
  );
  assert.equal(blockedHost.status, 403);
  assert.equal(calls, 1);

  // 3. Downgrade redirect to http:// is blocked with 403
  calls = 0;
  const blockedHttp = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/assetdelivery.roblox.com/v1/asset/?id=123"),
    ENV,
    async () => {
      calls += 1;
      return new Response(null, {
        status: 302,
        headers: { Location: "http://c0.rbxcdn.com/asset-hash" },
      });
    }
  );
  assert.equal(blockedHttp.status, 403);
  assert.equal(calls, 1);

  // 4. Exceeding 5 redirect hops returns 502
  calls = 0;
  const tooMany = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/assetdelivery.roblox.com/v1/asset/?id=123"),
    ENV,
    async () => {
      calls += 1;
      return new Response(null, {
        status: 302,
        headers: { Location: `https://c0.rbxcdn.com/hop-${calls}` },
      });
    }
  );
  assert.equal(tooMany.status, 502);
  assert.equal(calls, 6);
});

test("sets Vary: Origin on cached/uncached GETs and attaches CORS + error handling on passthrough", async () => {
  // Cached GET without Origin still includes Vary: Origin
  const cachedRes = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/c0.rbxcdn.com/abcdef123456"),
    ENV,
    async () => new Response("mesh", { status: 200 })
  );
  assert.equal(cachedRes.status, 200);
  assert.equal(cachedRes.headers.get("Vary"), "Origin");

  // Passthrough attaches CORS headers and Vary: Origin
  const env = { ...ENV, PASSTHROUGH_AUTH_HOST: "web.rustudio.org" };
  const passOk = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/auth.roblox.com/v2/login", {
      method: "POST",
      headers: { Origin: "https://rustudio.org" },
      body: "{}",
    }),
    env,
    async () => new Response("{}", { status: 200, headers: { "Content-Type": "application/json" } })
  );
  assert.equal(passOk.status, 200);
  assert.equal(passOk.headers.get("Access-Control-Allow-Origin"), "https://rustudio.org");
  assert.equal(passOk.headers.get("Vary"), "Origin");

  // Passthrough fetch failure returns 502 with CORS headers and Vary: Origin
  const passErr = await handleRequest(
    new Request("https://web.rustudio.org/__rbx/auth.roblox.com/v2/login", {
      method: "POST",
      headers: { Origin: "https://rustudio.org" },
      body: "{}",
    }),
    env,
    async () => {
      throw new Error("origin down");
    }
  );
  assert.equal(passErr.status, 502);
  assert.equal(passErr.headers.get("Access-Control-Allow-Origin"), "https://rustudio.org");
  assert.equal(passErr.headers.get("Vary"), "Origin");
});
