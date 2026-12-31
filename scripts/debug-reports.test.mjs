import test from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";

async function freePort() {
  const srv = net.createServer();
  try {
    await once(srv.listen(0, "127.0.0.1"), "listening");
    return srv.address().port;
  } finally {
    srv.close();
  }
}

async function waitReady(url) {
  for (let i = 0; i < 100; i++) {
    const res = await fetch(url).catch(() => null);
    if (res?.ok) return;
    await delay(50);
  }
  assert.fail(`Server did not become ready at ${url}`);
}

async function stopChild(child) {
  if (child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, "exit");
  child.kill();
  await exited;
}

async function startServer(t, extraEnv = {}) {
  const port = await freePort();
  const child = spawn(process.execPath, ["serve-web.mjs"], {
    cwd: import.meta.dirname,
    stdio: ["ignore", "pipe", "inherit"],
    env: {
      PATH: process.env.PATH,
      PORT: String(port),
      HOSTS: "127.0.0.1",
      MCP_EMBEDDED: "0",
      DISABLE_DIAG_LOG: "1",
      ...extraEnv,
    },
  });
  let stdout = "";
  child.stdout.on("data", (chunk) => {
    stdout += chunk.toString("utf8");
  });
  t.after(() => stopChild(child));
  const base = `http://127.0.0.1:${port}`;
  await waitReady(`${base}/__health`);
  return { base, getStdout: () => stdout };
}

test("saves manual Send Report uploads on /__debug_log and /__debug_report while discarding auto telemetry", { timeout: 20000 }, async (t) => {
  const reportsDir = fs.mkdtempSync(path.join(os.tmpdir(), "rustudio-reports-test-"));
  t.after(() => fs.rmSync(reportsDir, { recursive: true, force: true }));

  const { base, getStdout } = await startServer(t, { DEBUG_REPORTS_DIR: reportsDir });

  // Auto mobile telemetry and web auto-batches on /__debug_log must still be silently discarded.
  for (const ua of [
    "rustudio-ios/0.10.2",
    "rustudio-android/0.10.2",
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)",
    "",
  ]) {
    const res = await fetch(`${base}/__debug_log`, {
      method: "POST",
      headers: { "User-Agent": ua, "Content-Type": "text/plain; charset=utf-8" },
      body: "[auto-1234] [perf] fps=60",
    });
    assert.equal(res.status, 204);
  }
  assert.deepEqual(fs.readdirSync(reportsDir), []);

  // Manual Send Report from existing Desktop/iOS/Android builds uses `User-Agent: rustudio/<ver>` on /__debug_log.
  const batch1 = [
    "[tester-a1b2] [boot] platform=ios/aarch64 version=0.10.2 gpu=Apple A15 sid=tester-a1b2",
    "[tester-a1b2] [note] crashed opening place",
    "[tester-a1b2] [output] Cookie: .ROBLOSECURITY=TOPSECRET123",
    "[tester-a1b2] [diag] Authorization: Bearer SUPERSECRETTOKEN",
  ].join("\n");
  const r1 = await fetch(`${base}/__debug_log`, {
    method: "POST",
    headers: { "User-Agent": "rustudio/0.10.2", "Content-Type": "text/plain; charset=utf-8" },
    body: batch1,
  });
  assert.equal(r1.status, 204);
  assert.equal(r1.headers.get("x-report-id"), "tester-a1b2");

  // Second batch for the same report ID appends to the same file without repeating the header.
  const batch2 = "[tester-a1b2] [crash] panic at viewport.rs:42 _|WARNING:-DO-NOT-SHARE-THIS_RAWCOOKIE";
  const r2 = await fetch(`${base}/__debug_log`, {
    method: "POST",
    headers: { "User-Agent": "rustudio/0.10.2", "Content-Type": "text/plain; charset=utf-8" },
    body: batch2,
  });
  assert.equal(r2.status, 204);

  const files = fs.readdirSync(reportsDir);
  assert.equal(files.length, 1);
  assert.match(files[0], /^\d{8}-tester-a1b2\.txt$/);
  const content = fs.readFileSync(path.join(reportsDir, files[0]), "utf8");
  assert.equal((content.match(/^# received=/gm) || []).length, 1);
  assert.match(content, /# received=.*ua=rustudio\/0\.10\.2/);
  assert.match(content, /\[tester-a1b2\] \[note\] crashed opening place/);
  assert.match(content, /\[tester-a1b2\] \[crash\] panic at viewport\.rs:42/);
  assert.doesNotMatch(content, /TOPSECRET123|SUPERSECRETTOKEN|RAWCOOKIE/);
  assert.match(content, /\[REDACTED\]/);
  assert.match(content, /\[REDACTED_ROBLOSECURITY\]/);

  // stdout logs only metadata, never report contents.
  const out = getStdout();
  assert.match(out, /\[debug-report .*\] saved id=tester-a1b2/);
  assert.doesNotMatch(out, /crashed opening place|TOPSECRET123/);

  // Dedicated /__debug_report endpoint works with any User-Agent and sanitizes path traversal.
  const r3 = await fetch(`${base}/__debug_report`, {
    method: "POST",
    headers: {
      "User-Agent": "Mozilla/5.0",
      "X-Report-Id": "../../etc/passwd",
      "Content-Type": "text/plain; charset=utf-8",
    },
    body: "manual web snapshot line",
  });
  assert.equal(r3.status, 204);
  assert.equal(r3.headers.get("x-report-id"), "etcpasswd");
  const filesAfter = fs.readdirSync(reportsDir);
  assert.equal(filesAfter.length, 2);
  assert.ok(filesAfter.some((f) => /^\d{8}-etcpasswd\.txt$/.test(f)));

  // Fallback anonymous ID when neither header nor [sid] prefix is present.
  const r4 = await fetch(`${base}/__debug_report`, {
    method: "POST",
    body: "plain manual note without sid prefix",
  });
  assert.equal(r4.status, 204);
  assert.match(r4.headers.get("x-report-id") || "", /^anon-[0-9a-f]{4}$/);

  // GET must not expose stored reports.
  const getRes = await fetch(`${base}/__debug_report`);
  assert.equal(getRes.status, 404);
});

test("enforces rate limit, per-file cap, and oldest-first file pruning", { timeout: 20000 }, async (t) => {
  const reportsDir = fs.mkdtempSync(path.join(os.tmpdir(), "rustudio-reports-cap-"));
  t.after(() => fs.rmSync(reportsDir, { recursive: true, force: true }));

  const { base } = await startServer(t, {
    DEBUG_REPORTS_DIR: reportsDir,
    DEBUG_REPORT_RATE_LIMIT: "6",
    DEBUG_REPORT_MAX_FILE_BYTES: "1024",
    DEBUG_REPORT_MAX_FILES: "2",
  });

  // Upload 3 distinct reports -> oldest should be pruned down to 2 files.
  for (const id of ["rep-0001", "rep-0002", "rep-0003"]) {
    const res = await fetch(`${base}/__debug_report`, {
      method: "POST",
      body: `[${id}] [boot] platform=linux/x86_64`,
    });
    assert.equal(res.status, 204);
    await delay(15);
  }
  const files = fs.readdirSync(reportsDir).sort();
  assert.equal(files.length, 2);
  assert.ok(!files.some((f) => f.includes("rep-0001")), `expected rep-0001 pruned, got ${files}`);
  assert.ok(files.some((f) => f.includes("rep-0002")));
  assert.ok(files.some((f) => f.includes("rep-0003")));

  // Per-file size cap bounds repeated appends to the same report ID.
  const bigChunk = `[rep-0003] [diag] ${"x".repeat(600)}\n`.repeat(3);
  const capRes1 = await fetch(`${base}/__debug_report`, { method: "POST", body: bigChunk });
  assert.equal(capRes1.status, 204);
  const capRes2 = await fetch(`${base}/__debug_report`, { method: "POST", body: bigChunk });
  assert.equal(capRes2.status, 204);
  const cappedFile = files.find((f) => f.includes("rep-0003"));
  const cappedSize = fs.statSync(path.join(reportsDir, cappedFile)).size;
  assert.ok(cappedSize <= 1024, `expected file <= 1024 bytes, got ${cappedSize}`);

  // 6th request still allowed, 7th hits per-IP rate limit (429).
  const res6 = await fetch(`${base}/__debug_report`, { method: "POST", body: "[rep-0003] [note] 6th" });
  assert.equal(res6.status, 204);
  const res7 = await fetch(`${base}/__debug_report`, { method: "POST", body: "[rep-0003] [note] 7th" });
  assert.equal(res7.status, 429);
});

test("respects DISABLE_DEBUG_REPORTS=1 and systemd STATE_DIRECTORY", { timeout: 20000 }, async (t) => {
  const disabledDir = fs.mkdtempSync(path.join(os.tmpdir(), "rustudio-reports-off-"));
  const stateDir = fs.mkdtempSync(path.join(os.tmpdir(), "rustudio-state-"));
  const nestedState = path.join(stateDir, "rustudio-debug-reports");
  fs.mkdirSync(nestedState, { recursive: true });
  t.after(() => {
    fs.rmSync(disabledDir, { recursive: true, force: true });
    fs.rmSync(stateDir, { recursive: true, force: true });
  });

  const disabledSrv = await startServer(t, {
    DEBUG_REPORTS_DIR: disabledDir,
    DISABLE_DEBUG_REPORTS: "1",
  });
  const rOff = await fetch(`${disabledSrv.base}/__debug_report`, {
    method: "POST",
    body: "[off-1234] [boot] should not be saved",
  });
  assert.equal(rOff.status, 204);
  assert.deepEqual(fs.readdirSync(disabledDir), []);

  const stateSrv = await startServer(t, {
    STATE_DIRECTORY: nestedState,
  });
  const rState = await fetch(`${stateSrv.base}/__debug_log`, {
    method: "POST",
    headers: { "User-Agent": "rustudio/0.10.2" },
    body: "[sys-9999] [boot] saved via systemd StateDirectory",
  });
  assert.equal(rState.status, 204);
  const saved = fs.readdirSync(nestedState);
  assert.equal(saved.length, 1);
  assert.match(saved[0], /^\d{8}-sys-9999\.txt$/);
});
