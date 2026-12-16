# Rustudio Web — Architecture & Milestone Roadmap

> Fork of [`rippelz/rustudio`](https://github.com/rippelz/rustudio) targeting the browser via **Rust → WebAssembly (`wasm32-unknown-unknown`) + WebGPU / WebGL2 + `eframe`/`egui`**, with an optional lightweight backend proxy for Roblox APIs and CORS-restricted assets.

---

## 1. Architecture Decision & Why This Is Fastest

### Codebase Reality (`rippelz/rustudio` v0.6.0)
| Crate | Files | Rust LOC | Role |
|---|---:|---:|---|
| `rustudio-core` | 54 | 35,333 | Document (`rbx_dom_weak`), `.rbxl`/`.rbxm` I/O, math, terrain, meshes, assets |
| `rustudio-physics` | 32 | 30,159 | Rapier3D collision, Studio solver port, humanoid physics, queries |
| `rustudio-render` | 35 | 34,120 | `wgpu` renderer + 4,715 LOC of WGSL shaders, lighting, clouds, postfx |
| `rustudio-engine` | 132 | 107,763 | Luau (`mlua` + `luau0-src`), API domains, replication, GUI, audio, rigs |
| `rustudio-player` | 24 | 22,746 | Play session, character control, game menu, input |
| `rustudio-account` | 23 | 9,453 | Roblox session, asset delivery, Open Cloud, publishing |
| `rustudio-net` | 35 | 12,129 | Team Create QUIC (`quinn`) client & CloudEdit replication |
| `rustudio-profiler-ui` | 13 | 5,007 | MicroProfiler & script profiler UI |
| `rustudio` (`src/`) | 197 | 126,777 | Studio editor, `egui_dock` panels, Explorer, Properties, Gizmos, Terrain, Plugins |
| **Total** | **545** | **383,487** | **+ 4,715 LOC WGSL** |

### Why **Rust → WASM + WebGPU/WebGL2 + `eframe`/`egui`** is the fastest path (both to build and to run)
1. **Fastest to ship:** Reuses ~90% of the existing 383k lines of Rust and 4.7k lines of WGSL shaders instead of rewriting an entire Roblox-compatible editor, renderer, physics solver, and 1,500+ Luau APIs in TypeScript.
2. **Renderer is already browser-ready in spirit:** `rustudio-render` uses `wgpu` + WGSL, and [`crates/rustudio-render/src/gpu_caps.rs`](crates/rustudio-render/src/gpu_caps.rs) *already* implements:
   - `reduced_bindings()` for GPUs with `< 24` sampled textures/stage (WebGPU default is 16; WebGL2 is 16),
   - `sampled_msaa()` fallback for single-sample GL targets,
   - `compute()` capability checks (full GPU compute on WebGPU; CPU fallback on WebGL2).
3. **UI is already `eframe`/`egui`/`egui_dock`:** `eframe` 0.36 + `egui-wgpu` 0.36 natively support `wasm32-unknown-unknown` with WebGPU and WebGL2 (and `vendor/egui-wgpu` already includes `fragile-send-sync-non-atomic-wasm`).
4. **Fastest runtime:** Compiled WASM + WebGPU compute/render pipelines run at near-native speed with zero JS/DOM layout overhead per frame when rendering 50k-part places.
5. **Clean upstream syncing:** Keeping platform shims behind `#[cfg(target_arch = "wasm32")]` lets us merge upstream `rippelz/rustudio` improvements without breaking desktop builds.

### Known Technical Pivots (Accounted for Early)
| Area | Desktop Dependency | Hits | Browser Strategy |
|---|---|---:|---|
| Clocks | `std::time::Instant` | 164 | Re-export `web_time::Instant` via `rustudio_core::time` |
| Filesystem / Paths | `std::fs`, `dirs::`, `rfd::` | 856 | Virtual FS / OPFS + IndexedDB cache; `rfd::AsyncFileDialog` byte reads + browser download + drag-and-drop |
| Threading | `std::thread`, `rayon`, `pollster::block_on` | 239 | `wasm_bindgen_futures::spawn_local` + async job queue; single-threaded `rapier3d` first, optional `wasm-bindgen-rayon` (COOP/COEP) later |
| Compression | `zstd` (`zstd-sys` C) | — | Pure-Rust `ruzstd` for decode (+ pure-Rust/JS or WASI-clang for encode) on `wasm32` |
| HTTP / WS | `ureq`, `tungstenite` | 111 | Browser `fetch` (`web-sys`/`ehttp`) and browser `WebSocket`, routed through optional proxy for CORS |
| Audio | `rodio` | 23 | Web Audio API backend (`cpal` web / `web-sys::AudioContext`) |
| **Luau C++ VM** | `mlua` + `luau0-src` (C++17) | — | **Critical spike in M3:** compile `luau0-src` (no JIT) for `wasm32-unknown-unknown` via WASI-SDK `clang++` + `libc++` + `-fwasm-exceptions` (or Emscripten Web Worker fallback). Keep `rustudio-engine` optional via Cargo feature so **M1–M2 ship fast without waiting on C++ WASM linking**. |
| Desktop-only systems | `mcp`, `notify`, `keyring`, `quinn`, `hypr`, `control`, `libc` | 200+ | Gate behind `#[cfg(not(target_arch = "wasm32"))]`; replace Team Create QUIC later with WebTransport/WebSocket proxy |

---

## 2. Repository Layout & Remotes

- **`upstream`:** `https://github.com/rustudio-org/rustudio.git`

Planned new workspace crate/folder structure (additive, preserving desktop build):
- `crates/rustudio-web/` — WASM entry point (`wasm-bindgen`, `eframe::WebRunner`, JS/DOM bridge for file drop, clipboard, pointer lock, URL params, OPFS/IndexedDB).
- `web/` — Static web shell (`index.html`, `Trunk.toml` or Vite/esbuild wrapper, service worker, COOP/COEP headers config, loading screen, WebGPU/WebGL2 capability banner).
- `proxy/` (M6+) — Optional lightweight edge/proxy server (Cloudflare Worker or Rust Axum) for CORS-free Roblox asset delivery, `HttpService`, auth, and Team Create relay.

---

## 3. Milestones

### Next release candidate — Keep MCP connected during web updates

- [ ] Deploy versioned editor assets independently of the MCP relay. Keep old bundles available for open tabs and let users choose when to reload.
- [ ] Keep a stable client endpoint. Evaluate a dedicated relay service behind the existing URL before moving to `mcp.rustudio.org`. If the hostname changes, preserve existing URLs and test origin checks, OAuth and session ownership.
- [ ] During a refresh, keep the client session alive while the authenticated tab reconnects. Resume only after the intended place is ready. Bound the wait and report timeouts clearly. Never replay a mutation whose outcome is unknown.
- [ ] Verify a static update during a live call, a tab reload, a relay rollout and a failed reconnect. Confirm that clients need no manual reconfiguration, requests cannot reach a different place and mutations run at most once.

### Milestone 0 — Fork, Web Toolchain & Platform Abstraction Layer ✅
**Goal:** Establish the web fork, local dev loop, CI check, and thin platform-abstraction seams without breaking native desktop builds.

- [x] Fork `rippelz/rustudio` into private `rippelz/rustudio-web` with `upstream` remote configured.
- [x] Add `Trunk.toml` + `web/index.html` + `crates/rustudio-web` minimal `eframe::WebRunner` "hello canvas" boot shell (`wasm32-unknown-unknown`).
- [x] Add `rustudio_core::time` (`web-time` on `wasm32`, `std::time` on native) and `rustudio_core::task` (async/background work abstraction replacing raw `std::thread::spawn` + `pollster::block_on`).
- [x] Add Cargo feature flags on `rustudio` / `rustudio-core` so `web-editor` can initially compile without `rustudio-engine` / `rustudio-net` / `rustudio-player` (unblocking M1–M2 immediately).
- [x] Add GitHub Actions workflow checking `cargo check --target wasm32-unknown-unknown` on every push.

**Done when:** `trunk serve` boots a `rustudio-web` `eframe` canvas in a browser at 60 fps and native `cargo check` remains green.

---

### Milestone 1 — Browser 3D Place Viewer (`rustudio-core` + `rustudio-render` on WASM) ✅
**Goal:** Compile `rustudio-core` and `rustudio-render` to `wasm32-unknown-unknown` and render real Roblox places in the browser with WebGPU (and WebGL2 fallback).

- [x] Port `rustudio-core` to `wasm32`:
  - Replace `std::time::Instant` with `rustudio_core::time::Instant`.
  - Compile `zstd` via `zstd-sys` built-in `wasm-shim` (preserving full `rbx_binary` `.rbxl`/`.rbxm` support).
  - Gate `paths.rs`, `platform.rs`, `libc`, `dirs`, `ureq`, and `rustudio-account` cleanly behind `#[cfg(not(target_arch = "wasm32"))]` with browser-safe stubs.
  - Enable `getrandom` (`js`/`wasm_js`) and `chrono` `wasmbind`.
- [x] Port `rustudio-render` to `wasm32`:
  - Rewrite storage-buffer light bindings to UBO (`array<Light, 64>`) + remove `textureNumLevels` on WebGL2 (`max_storage_buffers_per_shader_stage == 0`), while preserving full storage buffers on WebGPU.
  - Wire `GpuCaps` + `required_limits` for `BrowserWebGpu` and WebGL2 (`Backend::Gl`).
  - Gate native threads (`std::thread::scope` / `Builder::spawn`) cleanly for single-threaded WASM.
- [x] Load built-in Demo place on startup + drag-and-drop / file picker (`rfd::AsyncFileDialog`) for `.rbxl`, `.rbxlx`, `.rbxm`, `.rbxmx` bytes directly in the browser.
- [x] Fly camera (right-drag + WASD/Q/E + wheel zoom) and Orbit camera + Explorer/Inspector + live `ClockTime` lighting in the browser canvas.

**Done when:** Opening `localhost:8088` renders the demo place in WebGPU (and falls back cleanly to WebGL2), and dropping any local `.rbxl` / `.rbxlx` file renders its parts, lighting, sky, meshes, decals, and terrain in the browser.

---

### Milestone 2 — Full Browser Studio Editor (Edit Mode Parity) 🚧 (1:1 Desktop UI Live)
**Goal:** Bring the full `rustudio` Studio UI and editing workflow to the browser.

- [x] Gate desktop-only editor modules (`mcp`, `control`, `hypr`, `file_sync`, `project_sync`/`notify`, `update`, `selftest` CLI, `native_loop`) behind `#[cfg(not(target_arch = "wasm32"))]`.
- [x] Port `src/file_dialog.rs` to byte-based async browser open/save (`rfd::AsyncFileDialog` + drag-and-drop + `<a download>` save).
- [x] Docked Studio workspace (`egui_dock`): exact 1:1 `RustudioApp` with Menu Bar, Top Row, 6-tab Ribbon, Viewport, Explorer, Properties (with embedded gzipped `api-dump.json`), Output, Studio Settings, Animation Editor, and MicroProfiler.
- [x] Full editing tools: Select / Move / Scale / Rotate / Transform gizmos, surface dragging, box selection, snapping, Undo / Redo, Copy / Cut / Paste / Duplicate, Group / Ungroup, Insert Object.
- [x] Script Editor tabs with Luau syntax highlighting (read/edit script sources; syntax errors wired in M3).
- [x] Terrain Editor brushes & generator in Edit mode.
- [x] Bundled default icons (Tabler outline + filled) and exact Studio dark theme (`theme.rs`, `ti.rs`).
- [x] Layout persistence via browser `localStorage` (`layout_store.rs`).
- [ ] Local place auto-save via OPFS / IndexedDB + Start Page built-in template picker.

**Done when:** A user can open or create a `.rbxl` place in the browser, edit instances/properties/terrain/scripts, undo/redo, refresh the page without losing autosaved work, and save/export a valid `.rbxl`/`.rbxlx`/`.rbxm` file back to disk.

---

### Milestone 3 — Luau VM on WASM (`luau0-src` + `mlua` + `rustudio-engine`) ✅
**Goal:** Compile and run real Luau 745 scripts against the full `rustudio-engine` DataModel in the browser.

- [x] **In-process Luau 745 C++17 VM on `wasm32-unknown-unknown`:**
  - Built all 9 vendored `luau0-src` C++17 libraries (`enable_codegen = false`) using `wasi-sdk` `clang++` + `libc++` + standard Wasm EH (`-fwasm-exceptions -mllvm -wasm-use-legacy-eh=false`) + browser WASI shim (`vendor/luau0-src/wasi_shim.c`) with zero external `wasi_snapshot_preview1` imports.
  - Explicitly invoked `__wasm_call_ctors()` once in `rustudio-web` `main()` so `wasm-ld` emits direct exports with zero `.command_export` wrappers.
- [x] Port full `rustudio-engine` (108k LOC) to `wasm32`:
  - Disabled `luau-jit` / `compile_native` on `wasm32`; added sampled `lua.set_interrupt` script-timeout watchdog without OS threads.
  - Replaced `std::time::Instant`/`SystemTime` with `rustudio_core::time` and added browser-safe offline seams for cloud/chat/HTTP/datastore/audio domains.
  - Wired virtual Studio VFS (`studio_vfs`) for `PlayerScripts`, CoreScripts, avatar rigs, and local assets.
- [x] Wired Script Editor live Luau syntax diagnostics and runtime execution in the browser.

**Done when:** Real Luau scripts (`Script`, `LocalScript`, `ModuleScript`) compile, execute against the DataModel (`Instance.new`, signals, `task.wait`, `TweenService`, `CollectionService`, `require`), and print/warn/error with stack traces into the browser Output panel.

---

### Milestone 4 — Play Mode in the Browser (`rustudio-physics` + `rustudio-player`) ✅ (Audio Playback Next)
**Goal:** Press **Play (F5)** or **Run (F8)** in the website and play the place with real physics, characters, GUIs, and audio; press **Stop (Shift+F5)** to restore Edit state cleanly.

- [x] Port `rustudio-physics` (30k LOC) to `wasm32`:
  - Single-threaded Rapier3D + Studio solver, inline convex hulls (`FIDELITY_HULL`), and synchronous frame stepping without OS worker threads.
- [x] Port `rustudio-player` (23k LOC) to `wasm32`:
  - Server + Client dual-DataModel simulation & replication per frame, with immediate character/GUI replication ahead of `StreamingEnabled` backlogs (`apply_immediate_with_deferred`).
  - Keyboard, mouse, scroll wheel input (`UserInputService`, `ContextActionService`) and default Roblox Studio `PlayerModule` (`CameraModule` + `ControlModule`) + `RbxCharacterSounds`.
  - Full `ScreenGui`, `SurfaceGui`, and `BillboardGui` rendering & input hit-testing.
  - Full R15 & R6 Humanoid rigs (bundled mesh & animation assets), procedural & keyframe animations, and built-in default `Health` & `Animate` character scripts.
  - Clean **Stop (Shift+F5)** restoration of the exact edit DataModel.
- [ ] Web Audio playback (`AudioContext` backend) unlocked cleanly on user Play gesture + Browser Pointer Lock API polish.

**Done when:** Pressing Play in the browser spawns a controllable R15/R6 character in the Castle place (and user-uploaded `.rbxl` places) with working collisions, Luau gameplay scripts, GUIs, and Stop restores the exact edit DataModel.

---

### Milestone 5 — Web Performance, Asset Caching, Packaging & Responsive UX
**Goal:** Make the website feel fast, lightweight to load, and reliable on everyday laptops and browsers.

- [ ] **Bundle & load-time optimization:**
  - `opt-level = "z"` / LTO + `wasm-opt -Oz` + Brotli compression (target `< 8–12 MB` brotli-compressed initial WASM).
  - Move large static data (`api-dump.json`, default rigs/scripts, fonts, templates) out of `.wasm` into lazily-fetched, content-hashed static assets cached in IndexedDB / Cache API.
  - Show a clean HTML/CSS boot progress bar (downloading WASM → compiling → initializing WebGPU/WebGL2).
- [ ] **Browser caching & storage:**
  - Persistent IndexedDB / OPFS cache for decoded meshes, textures, material packs, and convex collision decompositions.
  - Memory budget guardrails for WASM's 32-bit 4 GiB address space (aggressive texture mip/VRAM caps and asset eviction).
- [ ] **Optional multithreading (progressive enhancement):**
  - Cross-Origin Isolation (`COOP`/`COEP`) + `wasm-bindgen-rayon` / Web Worker offload for mesh collision decomposition, `.rbxl` binary parsing, and parallel Rapier stepping when `SharedArrayBuffer` is available, with clean single-thread fallback.
- [ ] **Web-native polish:**
  - Shareable URL parameters (`?template=baseplate`, `?place=<url>`, `?play=1` for instant "Play-only" embed mode).
  - Fullscreen toggle, browser clipboard integration, beforeunload unsaved-changes prompt, and touch/tablet pan/orbit support.

**Done when:** Cold load on a standard broadband connection boots to an interactive 3D viewport in `< 5 s`, repeat visits load from cache in `< 1 s`, and medium-to-large places run smoothly without hitting WASM OOM.

---

### Milestone 6 — Optional Backend Proxy: Roblox Assets, Cloud Places & `HttpService`
**Goal:** Enable Roblox asset loading, material texture packs, avatars, `HttpService`, and optional Roblox account integration that browsers block via CORS.

- [ ] Build lightweight `proxy/` service (Cloudflare Worker or Rust Axum server) with strict allowlists, rate limiting, and edge caching:
  - Public Roblox asset delivery proxy (meshes, textures, decals, animations, material packs) with immutable content caching.
  - Optional authenticated session forwarding (never persisting user cookies server-side; encrypted/ephemeral per-request forwarding with explicit user consent).
  - Opt-in `HttpService` / WebSocket CORS relay for Play mode.
- [ ] Port `rustudio-account` (9k LOC) to `wasm32`:
  - Replace `ureq` with async `fetch` targeting configurable `proxy_url`.
  - Replace OS `keyring` with opt-in session storage (in-memory by default, optional encrypted browser storage).
  - Wire Open from Roblox, Toolbox / Creator Store search & insert, Avatar dressing, and Save/Publish to Roblox.
- [ ] Keep 100% of offline / local `.rbxl` editing & Play functional when no proxy is configured.

**Done when:** Places referencing `rbxassetid://` meshes, decals, sounds, material packs, and avatars load visually in the browser when pointed at the proxy, while static/offline mode continues working with zero backend dependency.

---

### Milestone 7 — Production Hosting, Browser CI & Team Create Bridge
**Goal:** Ship a public/staging website with automated browser verification and a path to live collaborative editing.

- [ ] **CI/CD & Hosting:**
  - GitHub Actions builds release WASM (`wasm-opt` + brotli) and deploys preview + production builds to Cloudflare Pages (with COOP/COEP headers) + optional Worker proxy.
  - Automated **Playwright** browser tests (WebGPU/SwiftShader WebGL2): boot canvas, load demo place, open `.rbxl`, run Luau test script, enter/exit Play mode, verify zero console/Output errors and screenshot diff.
- [ ] **Team Create over the Web (optional stretch / post-launch):**
  - Because browsers cannot open raw UDP sockets for `quinn` QUIC (`rustudio-net`), add a WebTransport / WebSocket ↔ QUIC relay in `proxy/` so `rustudio-net` can join live Team Create sessions from the browser.

**Done when:** Every PR gets an automated preview URL and passing Playwright browser smoke suite, and production stays green across Chrome, Edge, Firefox, and Safari (WebGPU + WebGL2).
