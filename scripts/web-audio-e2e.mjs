#!/usr/bin/env node
/**
 * Plays generated tones in the built site (dist/) in a headless browser and
 * checks what reaches the speakers: AudioPlayer -> AudioFilter ->
 * AudioDeviceOutput, the same without AudioWorklet or a 48 kHz context, a
 * legacy Sound under an EqualizerSoundEffect and one the browser can't decode,
 * mute, and the autoplay rule.
 *
 *   node scripts/web-audio-e2e.mjs DIR [chromium|firefox|webkit]
 *
 * DIR holds 1.wav, 2.ogg, 3.mp3 and 4.flac: 20 s of 440 Hz and 5 kHz at the
 * same level. They are served as rbxassetid://1 to 4, so nothing is
 * downloaded from Roblox. Needs Playwright (PLAYWRIGHT=its module's path), and
 * a GPU for Firefox, which has no software WebGL2 when headless.
 */
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const [DIR, ENGINE = "chromium"] = process.argv.slice(2);
const PORT = Number(process.env.AUDIO_E2E_PORT || 18090);
const BASE = `http://127.0.0.1:${PORT}`;
const playwright = await import(process.env.PLAYWRIGHT || "playwright");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const tones = Object.fromEntries(fs.readdirSync(DIR).map((f) => [f.split(".")[0], fs.readFileSync(path.join(DIR, f))]));

/** Answers asset downloads with the tones and refuses everything else. */
async function roblox(route) {
  const req = route.request();
  const url = new URL(req.url());
  if (process.env.VERBOSE) console.log(`  ${req.method()} ${url.pathname}`);
  const tone = url.pathname.match(/\/tone\/(\d+)$/)?.[1];
  if (tone) return route.fulfill({ body: tones[tone], headers: { "Access-Control-Allow-Origin": "*" } });
  const location = (id) => ({ locations: [{ location: `https://c0.rbxcdn.com/tone/${id}` }] });
  const missing = { errors: [{ code: 404, message: "not found" }] };
  const single = url.pathname.match(/\/v2\/assetId\/(\d+)$/)?.[1];
  if (tones[single]) return route.fulfill({ json: location(single) });
  if (url.pathname.endsWith("/v2/assets/batch")) {
    const json = JSON.parse(req.postData() || "[]").map((a) => ({
      requestId: a.requestId,
      ...(tones[a.assetId] ? location(a.assetId) : missing),
    }));
    return route.fulfill({ json });
  }
  return route.fulfill({ status: 404, json: missing });
}

/** In the page: listens to everything that goes to the speakers. */
function tapSpeakers({ worklets, rate, decodes }) {
  if (!worklets) delete window.AudioWorkletNode;
  if (!decodes) BaseAudioContext.prototype.decodeAudioData = async () => { throw new Error("no"); };
  if (rate) {
    const Context = window.AudioContext;
    window.AudioContext = class extends Context {
      constructor(options) {
        if (options?.sampleRate) throw new DOMException("no", "NotSupportedError");
        super({ sampleRate: rate });
      }
    };
  }
  const taps = new Map();
  const connect = AudioNode.prototype.connect;
  AudioNode.prototype.connect = function (to, ...rest) {
    if (to === this.context.destination) {
      if (!taps.has(this.context)) {
        const tap = this.context.createAnalyser();
        tap.fftSize = 16384;
        tap.smoothingTimeConstant = 0;
        connect.call(tap, to);
        taps.set(this.context, tap);
      }
      to = taps.get(this.context);
    }
    return connect.call(this, to, ...rest);
  };
  window.__heard = () => {
    const [tap] = taps.values();
    if (!tap) return { state: "none", rms: 0 };
    const x = new Float32Array(tap.fftSize);
    tap.getFloatTimeDomainData(x);
    const spectrum = new Float32Array(tap.frequencyBinCount);
    tap.getFloatFrequencyData(spectrum);
    const hz = tap.context.sampleRate / tap.fftSize;
    const level = (f) => Math.max(...spectrum.slice(Math.round(f / hz) - 3, Math.round(f / hz) + 4));
    // The longest run of silence in the window: a gap in the stream.
    let gap = 0;
    for (let i = 0, run = 0; i < x.length; i++) {
      run = x[i] === 0 ? run + 1 : 0;
      gap = Math.max(gap, run);
    }
    return {
      state: tap.context.state,
      rate: tap.context.sampleRate,
      rms: Math.sqrt(x.reduce((s, v) => s + v * v, 0) / x.length),
      loudest: spectrum.indexOf(Math.max(...spectrum)) * hz,
      low: level(440),
      high: level(5000),
      gapMs: (gap / tap.context.sampleRate) * 1000,
    };
  };
}

async function open(browser, tap) {
  const page = await browser.newPage({ viewport: { width: 640, height: 480 } });
  if (process.env.VERBOSE) page.on("console", (m) => console.log(`  page: ${m.text().slice(0, 300)}`));
  page.on("pageerror", (e) => console.log(`  page error: ${e.message.slice(0, 500)}`));
  await page.addInitScript(tapSpeakers, tap);
  await page.route("**/__rbx/**", roblox);
  await page.route("https://c0.rbxcdn.com/tone/*", roblox);
  const session = `audio${Math.random().toString(36).slice(2, 12)}`;
  const token = "audiotoken0123456789";
  await page.goto(`${BASE}/?mcp=1&mcp_session=${session}&mcp_token=${token}&webgl=1`);
  let id = 0;
  let sid = null;
  const rpc = async (method, params) => {
    const res = await fetch(`${BASE}/__mcp/${session}`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Accept: "application/json, text/event-stream",
        Authorization: `Bearer ${token}`,
        ...(sid ? { "Mcp-Session-Id": sid } : {}),
      },
      body: JSON.stringify({ jsonrpc: "2.0", id: ++id, method, params }),
    });
    sid ??= res.headers.get("mcp-session-id");
    const text = await res.text();
    const data = text.split("\n").filter((l) => l.startsWith("data: ")).pop();
    return JSON.parse(data ? data.slice(6) : text);
  };
  for (let i = 0; ; i++) {
    const health = await (await fetch(`${BASE}/__mcp_health`)).json();
    if (health.active_tabs >= 1) break;
    if (i > 480) throw new Error("the page didn't start");
    await sleep(250);
  }
  await rpc("initialize", { protocolVersion: "2025-11-25", clientInfo: { name: "web-audio-e2e", version: "1" } });
  const tool = async (name, args) => {
    const r = await rpc("tools/call", { name, arguments: args });
    const text = r.result?.content?.[0]?.text;
    assert.equal(r.result?.isError, false, `${name}: ${JSON.stringify(r).slice(0, 2000)}`);
    return text;
  };
  const luau = async (code) => {
    const r = JSON.parse(await tool("run_luau", { target: "client", code, timeout: 60 }));
    assert.ok(!r.error, r.error);
    if (process.env.VERBOSE && r.output) console.log(`  output: ${r.output}`);
    return r.returned;
  };
  await tool("ui_action", { action: "new" });
  await sleep(1000);
  await tool("play", { mode: "play" });
  return { page, tool, luau, heard: () => page.evaluate(() => window.__heard()) };
}

const GRAPH = `
  local function graph(id)
    local player, filter = Instance.new("AudioPlayer"), Instance.new("AudioFilter")
    local out = Instance.new("AudioDeviceOutput")
    filter.FilterType, filter.Frequency = Enum.AudioFilterType.Lowpass24dB, 1200
    player.Asset, player.Looping = "rbxassetid://" .. id, true
    for _, ends in { { player, filter }, { filter, out } } do
      local wire = Instance.new("Wire")
      wire.SourceInstance, wire.TargetInstance, wire.Parent = ends[1], ends[2], out
    end
    player.Name, player.Parent, filter.Parent, out.Parent = "Tone", out, out, workspace
    out.Name = "Graph"
    return player
  end
`;

const isTone = (h, what) => {
  console.log(`  ${what}: ${JSON.stringify(h)}`);
  assert.equal(h.state, "running");
  assert.ok(h.rms > 0.05, `${what}: silent`);
  assert.ok(Math.abs(h.loudest - 440) < 4, `${what}: ${h.loudest} Hz`);
  assert.ok(h.low - h.high > 12, `${what}: the effect did nothing`);
};

/** The best of a few windows: a software-rendered page may stall now and then. */
async function settled(p, what) {
  let h;
  for (let i = 0; i < 10; i++) {
    h = await p.heard();
    if (h.rms > 0.05 && h.gapMs < 1) break;
    await sleep(500);
  }
  isTone(h, what);
  assert.ok(h.gapMs < 1, `${what}: gaps`);
}

const server = spawn(process.execPath, [path.join(ROOT, "scripts/serve-web.mjs")], {
  env: { ...process.env, PORT: String(PORT), HOSTS: "127.0.0.1", DISABLE_DIAG_LOG: "1" },
  stdio: "ignore",
});
const browser = await playwright[ENGINE].launch({
  args: ENGINE === "chromium" ? ["--mute-audio", "--enable-unsafe-swiftshader", "--ignore-gpu-blocklist"] : [],
});
try {
  for (let i = 0; i < 40 && !(await fetch(`${BASE}/__mcp_health`).catch(() => null))?.ok; i++) await sleep(100);
  console.log(`${ENGINE} ${browser.version()}`);

  const p = await open(browser, { worklets: true, decodes: true });
  // Before the page's first click the graph runs unheard; after it, it is
  // heard from where it is.
  const [length, before] = await p.luau(`${GRAPH}
    local player = graph(2)
    local waited = 0
    while not player.IsReady and waited < 30 do waited += task.wait() end
    player:Play()
    task.wait(1)
    return player.TimeLength, player.TimePosition
  `);
  assert.ok(Math.abs(length - 20) < 0.001, `the tone is ${length} s long`);
  assert.ok(before > 0.5, `TimePosition stands at ${before} before the first click`);
  const blocked = await p.heard();
  console.log(`  before the first click: ${JSON.stringify(blocked)}, TimePosition ${before}`);
  await p.page.mouse.click(320, 300);
  const clicked = Date.now();
  await sleep(1500);
  await settled(p, "AudioPlayer (ogg) -> AudioFilter -> AudioDeviceOutput");
  const [after] = await p.luau(`return workspace.Graph.Tone.TimePosition`);
  const secs = (Date.now() - clicked) / 1000;
  console.log(`  TimePosition ${secs} s after it: ${after}`);
  assert.ok(after - before > secs - 0.3, "the sound stood still when the page's audio started");

  await p.tool("ui_action", { action: "mute" });
  await sleep(1500);
  const muted = await p.heard();
  assert.ok(muted.rms < 1e-4, `muted, but the level is ${muted.rms}`);
  await p.tool("ui_action", { action: "mute" });
  await sleep(1000);

  for (const [id, format] of [[1, "wav"], [3, "mp3"], [4, "flac"]]) {
    const [long] = await p.luau(`${GRAPH}
      workspace.Graph:Destroy()
      local player = graph(${id})
      local waited = 0
      while not player.IsReady and waited < 30 do waited += task.wait() end
      player:Play()
      return player.TimeLength
    `);
    assert.ok(Math.abs(long - 20) < 0.06, `${format}: ${long} s long`);
    await sleep(1000);
    await settled(p, format);
  }

  await p.luau(`
    workspace.Graph:Destroy()
    local sound, eq = Instance.new("Sound"), Instance.new("EqualizerSoundEffect")
    eq.HighGain, eq.MidGain, eq.LowGain, eq.Parent = -80, -80, 0, sound
    sound.SoundId, sound.Volume, sound.Looped, sound.Parent = "rbxassetid://2", 1, true, workspace
    sound:Play()
  `);
  await sleep(2500);
  await settled(p, "Sound under an EqualizerSoundEffect");
  await p.page.close();

  const q = await open(browser, { worklets: false, rate: 44100, decodes: false });
  await q.page.mouse.click(320, 300);
  await q.luau(`${GRAPH}
    local player = graph(2)
    while not player.IsReady do task.wait() end
    player:Play()
  `);
  await sleep(1500);
  await settled(q, "without AudioWorklet, at 44.1 kHz");
  await q.luau(`
    workspace.Graph:Destroy()
    local sound = Instance.new("Sound")
    sound.SoundId, sound.Volume, sound.Looped, sound.Parent = "rbxassetid://2", 1, true, workspace
    sound:Play()
  `);
  await sleep(1500);
  const plain = await q.heard();
  console.log(`  Sound the browser can't decode: ${JSON.stringify(plain)}`);
  assert.ok(plain.rms > 0.1 && Math.abs(plain.low - plain.high) < 3, "a Sound the browser can't decode is silent");
  console.log("ok");
} finally {
  await browser.close();
  server.kill();
}
