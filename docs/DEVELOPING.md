# Developing rustudio

## Viewport Fullscreen (desktop)

The maximize icon next to Device Simulator in the Test toolbar, or View >
Viewport Fullscreen (F11), opens an immersive borderless viewport on the
current monitor. Edit mode previews the scene; Client Play keeps the game
and its input running. The device simulator is bypassed while keeping the
user's saved Performance 3D resolution setting. F11 always exits; Escape
exits in Edit mode (while in Play mode Escape goes to the game so the
in-game menu stays reachable). Shift+F5 stops Play and restores the editor.
The entry and Escape bindings are listed in Customize Shortcuts.
The dock tree and saved preferences are not replaced or reset. Detached
panels reopen using their last reported geometry (positioning depends on the
window manager). Exclusive fullscreen and monitor selection are not included.

Validation on a real desktop (not the offscreen runner):

```sh
cargo check -p rustudio -j 4
cargo test --profile quick -p rustudio --lib viewport_fullscreen -j 4
# Replace the path with a local test place. Capture before, during and after.
rustudio /path/to/place.rbxl --play --key F11@2 --key F11@6 \
  --shots 1,4,8 --screenshot fullscreen.png
```

Compare the window and `.view.png` captures: during fullscreen the viewport
must fill the monitor's physical pixel dimensions; afterward the dock splits
and active tabs must match the first capture. Repeat with a second monitor,
a HiDPI display, a detached panel, the Device Simulator and a saved 50%
3D resolution setting. Manually test alt-tab, game keyboard/mouse, Escape
with and without a game TextBox/capture, Shift+F5, and closing/reopening while
fullscreen. Check that saved layout and resolution preferences are unchanged.

## Command-line options

Use `--play-host IP:PORT --play-invite NEW_FILE` with a place to start a
native network playtest. Join from a second process with
`--play-connect IP:PORT --play-invite FILE`. The invitation grants
access to the running session. Use the same build on both ends. The host
and guest use RPL6, which carries voice chat.
RPL2 to RPL5 builds cannot join. See [Networked Play](../checks/parity/network-play.md)
for a local example, test commands and limits.

Mostly for automated testing and benchmarking.

```sh
rustudio --screenshot out.png # draw ~120 frames, save the window, exit
# The same without a window or editor, and without waiting between the frames
# while nothing is loading (about 1.2 s instead of 2.9 s):
rustudio place.rbxl --headless --no-ui --screenshot out.png
rustudio --self-test out.json # drive the editor with scripted input, exit
rustudio place.rbxl --bench out.json [--play] [--seconds 10] # frame times (avg, 1% low, slowest frames)
rustudio --stats place.rbxl # what's in a place (counts by class)
rustudio --camera X,Y,Z,YAW,PITCH ... # start the camera somewhere (degrees)
# Play a place and look at it like Studio's 863×675 view: click at 40 s, run
# Luau on the client at 45 s, screenshot (plus FILE.view.png) and Output at 50 s
rustudio place.rbxl --play --window 1148x1072 --click 110,143@40 \
  --luau client probe.luau@45 --screenshot shot.png --shot-after 50 --log out.txt
# Several shots timed from the start of Play: shot-2s.png, shot-10s.png, ...
# (each with .view.png, the viewport alone) and shot.frames.json (frame times)
rustudio place.rbxl --play --from-play --shots 2,5,10,20,40 --screenshot shot.png
# The same shots on simulated time, as fast as the machine allows (a 10 s shot
# of the demo place: 7 s instead of 11 s; most of the rest is Play starting).
# See "Play on simulated time" below for what differs:
rustudio place.rbxl --headless --play-only --from-play --shots 2,5,10 --screenshot shot.png \
  --fixed-dt 1/60
# A fractional time keeps its decimals (--shots 2.5 -> shot-2.5s.png, 6 or 6.0
# -> shot-6s.png); every file written is printed as "[shot] /abs/path.png" on
# stdout and at the end of the --log file.
# Click a TextBox, type into it, press Enter; turn the wheel at a view position
# (over a ScrollingFrame) instead of the centre:
rustudio place.rbxl --play --from-play --shots 5 --screenshot t.png \
  --click 120,95@2 --type "hello"@2.5 --key Enter@3 --wheel -3@4:400,250
# The Device Simulator on one of Studio's devices (ids in
# crates/rustudio-core/src/devices.rs), upright; with a device, --click and
# --ldrag positions are the device screen's points; --action switches it
# mid-run (device:ID, device:none, device_rotate, device_simulator,
# device_form:mobile|desktop|console|headset, device_scaling:fit|actual|physical,
# device_popup:devices|scaling|lan|quality|touch, device_calibrate, device_manage,
# device_back, device_controller: the virtual controller, keys as a gamepad,
# device_pad_layout:generic|xbox); on a phone or tablet the left button is a finger, and
# --ldrag alt+X1,Y1>X2,Y2@S / alt+shift+… pinches / pans with two fingers:
rustudio place.rbxl --play-only --window 1914x718 --device iphone_14 --portrait \
  --action device:xbox@8 --screenshot d.png --shot-after 10
# A Roblox client at a device pixel scale (a HiDPI display, headless only):
# the GUI lays out in the 1200x900 logical view (--click positions too) and
# draws 1.5 device px per px, so the shots are 1800x1350. Text sizes, line
# heights and TextBounds follow the device px as Roblox's do.
rustudio place.rbxl --headless --play-only --window 1200x900 --device-scale 1.5 \
  --screenshot hidpi.png --shot-after 2
# One window straight into Play Solo, with only the game (no editor UI, plugins or
# addons) and your own settings, account and sound. Studio's shortcuts go to the
# game. The place file is read, never saved. Leave in the in-game menu or closing
# the window stops Play (BindToClose runs; closing again ends it at once) and exits
# 0. Startup failures exit 1. Invalid arguments or an unreadable place exit 2.
# A client or server crash exits 3 with details on stderr.
# Capture and input options work here. Use separate files for the input place
# and all outputs, including --log and --result. Combining this with another
# mode, --device, --action or --plugin is an error.
rustudio --playtest-only place.rbxl
rustudio --write-corpus tools/fidelity/corpus # regenerate the demo / control places
cargo test --workspace # unit tests (undo/redo, files, Luau runtime, physics, meshes, FBX, GUI, PKCE)
```
The tests don't look at your files: each test binary starts with an empty home
folder of its own (`isolate_tests!` at the crate root,
crates/rustudio-core/src/test_files.rs), so your settings, asset cache and
Roblox Studio install change neither their result nor their speed. Tests that
need Studio's files say `SKIPPED ...` and pass. `RUSTUDIO_TEST_REAL_FILES=1`
runs them with your files:
`RUSTUDIO_TEST_REAL_FILES=1 cargo test -p rustudio-player`. Do that after a
change to the default scripts, the PlayerModule's input or Studio's fonts. A new
crate whose tests use rustudio-core needs the `isolate_tests!` line too.

### Play on simulated time

Play runs in real time unless `--fixed-dt 1/60` is given. With it every frame
advances the game by 1/60 s, however long the frame took, and three runs of the
demo place gave the same pictures to the pixel. What differs from real time:

- `os.clock`, `tick`, `os.time`, `task.wait`, physics, tweens, animations and
  sound positions follow simulated time. The date starts at 2026-01-01.
- Downloads cost no simulated time: a frame waits for those in flight (up to
  60 s), so assets are never seen loading. HTTP requests of scripts are not
  waited for: in simulated time their answers come late.
- The server and the client run in turn on one thread, with no lag between them
  (`--rtt` adds some). Bugs of the threaded Play don't show.
- The automatic graphics quality still follows real frame times, so a glow or a
  shadow can differ from a real-time shot. `RUSTUDIO_PERF_QUALITY=manual` keeps
  both at full quality.
- Heavy frames don't slow the game down. Use real time or `--bench` for
  performance and stutter.
`RUSTUDIO_DETERMINISTIC=1` makes a run reproducible, for comparing with REE:
the Play VM's random seed is fixed, objects get ids in creation order, and
neither the settings file nor the game-settings file is read or written.
Off by default; only the value `1` enables it. Any other value no longer
skips loading the settings file, as it did before.
`RUSTUDIO_GUI_DEBUG=1` logs GUI clicks and remote calls to Output;
`RUSTUDIO_NO_GUI=1` hides every GUI (to tell GUI from 3D in a picture).
`RUSTUDIO_TEXT_SUBPIXEL` sets how GUI text advances from glyph to glyph.
Unset or `off`, the default, gives whole-pixel text: each glyph's exact
advance is rounded to a whole device pixel on its own. `on` (or `true`,
`1`) gives quarter-pixel text: one pen runs through the whole text and only
its position is rounded, so "11111" in Montserrat Bold at 18 px is 31 px
where whole pixels give 30. Whole pixels are the default because the Roblox
client captures rustudio is checked against were taken that way: RUR's
text and layout datasets and REE's text probes (text_fit is 232 of 238 lines
with whole pixels, 120 with the pen). The value is read once at startup.
`RUSTUDIO_HEADLESS_HZ=144` paces a headless run (and a `--bench` with it,
which is otherwise unpaced) at that display rate instead of 60 Hz, to see
how Play behaves on a faster monitor.
`RUSTUDIO_MOTION_TRACE=FILE` writes how the player's character moves from
one displayed frame to the next, for finding stutter: a line for each
displayed frame, gameplay step and worker step
(crates/rustudio-core/src/motion_trace.rs).
`RUSTUDIO_PRESENT_TRACE=FILE` writes the window's frame timeline, for
finding missed refreshes: per frame, when its redraw came, the UI pass,
the swapchain acquire, submit and present, when the GPU finished it and,
on Wayland, when and on which vblank the compositor showed it
(`wp_presentation`), all in CLOCK_MONOTONIC µs (src/present_trace.rs).
On Wayland the window paces its frames to that presentation clock: one
frame starts each refresh, timed to be ready mid-refresh, while the frame
before it may still be on its way to the screen (src/present_pacing.rs;
without the protocol, winit's frame-callback pacing).
`WGPU_ADAPTER_NAME=NAME` (wgpu's own variable) runs rustudio, windowed or
`--headless`, on the GPU whose name contains NAME in any case, e.g. `7700S`
or `780M` on a hybrid laptop; `vulkaninfo --summary` lists the names.
Without it rustudio takes a discrete GPU before an integrated one, as
Studio runs on the high-performance GPU of a hybrid laptop (observed: it
uses the discrete GPU by default). A software rasterizer (llvmpipe, WARP)
is taken only when no real GPU can draw, even if named;
`WGPU_FORCE_FALLBACK_ADAPTER=1` picks it
(crates/rustudio-render/src/gpu_caps.rs). The diagnostic log's
`GPU:` line names the GPU in use.

The `--bench` report (round 20) has, besides avg / 1%-low fps and the
section timers per frame (`play_tick`, `p6b_lua`, `gui_walk`, `gui_mesh`,
`ray_parts`, … and `between_frames`, the time outside the frame's own work),
`lua`: the slowest Lua by connection ("Chunk:line Event"), by resumed
thread ("(resume) Chunk:line" where it waits) and by script start, and
`api`: the slowest engine members called from Lua ("call
FindPartOnRayWithIgnoreList", "index Position") with their call counts.
`RUSTUDIO_HITCH=1` prints every Lua resume over 10 ms (with the engine
calls inside one over 300 ms) and every engine call over 5 ms, to find
hitches.
`RUSTUDIO_BENCH_SLOW=MS` prints `BENCH_SLOW <end> <ms> <work ms>` for each
measured frame of MS or more, `<end>` in CLOCK_MONOTONIC seconds, so samples
from `perf record -k CLOCK_MONOTONIC` can be matched to the slow frames.
The cost of script execution per operation (pure Luau, property reads and
writes, methods, datatypes, event handlers, task.spawn / defer / wait) is
measured offline by an ignored engine test, in ns and user-space
instructions per op (crates/rustudio-engine/src/luau_bench.rs; `_FILTER`,
`_OUT=file.json` and `_MS` settings there):
`cargo test --profile agent -p rustudio-engine --lib luau_bench -- --ignored --nocapture`.
`RUSTUDIO_SAVE_PLACE=FILE.rbxl` writes the Workspace and Lighting as
drawn at the first `--shots` / `--screenshot` shot (a played map, for
offline repros; PackageLinks left out). `RUSTUDIO_CULL_OFF=LIST` switches
culling stages off (`occlusion`, `frustum`, `lod`, `distance` or `all`),
and `RUSTUDIO_CULL_OFF_FILE=PATH` reads the same list from PATH every
frame while it exists, to compare one view with and without a stage.
`RUSTUDIO_RESHADE_PATH=FOLDERS` and `RUSTUDIO_RESHADE_PRESET=FILE.ini` run
ReShade effects on the 3D view for one run, instead of the ones chosen in
Window > 3D > ReShade Effects, and save nothing: the folders hold `.fx` and
`.fxh` files and textures (several are separated as in `PATH`), and the
preset is ReShade's own format, e.g. `Techniques=Invert@Invert.fx`. Both are
needed, and a place never turns effects on. What an effect does wrong is in
the panel and in the diagnostic log. Vulkan, DirectX 12 and Metal only
(crates/rustudio-render/src/reshade, crates/rustudio-player/src/reshade.rs).

On macOS there is no gamescope: `--screenshot`, `--self-test` and `--bench`
open a normal window (keep it in front; macOS slows down hidden windows).
On Linux, `--screenshot`, `--self-test` and `--bench` run inside a headless gamescope,
so they never open a window on your screen (`RUSTUDIO_VISIBLE_TESTS=1` shows
them). gamescope's own lines (and its Xwayland's and Vulkan WSI layer's) stay
out of the console: rustudio's stdout / stderr come through, gamescope's are
shown only when the run fails. The self-test's last step opens your place
(set `RUSTUDIO_PERF_PLACE` to a local place file) read-only,
plays it for 5 s and records the average and 1%-low frame times.

## Voice chat and the microphone

[VOICE-CHAT.md](VOICE-CHAT.md) says what works and when the microphone is on.
`crates/rustudio-engine/src/microphone.rs` is the only code that opens it, and
only after `Microphone::arm`, which the windowed apps call for runs a person
drives. Tests give a client their own `Microphone` with a made-up device
(`media::voice::use_microphone`) and never touch the real one.

## Which crate do I edit?

| Package | Edit here for |
|---|---|
| `rustudio` (root) | Studio UI, editing tools, plugins, and project workflows |
| `rustudio-core` | Documents, undo, file I/O, math, assets, meshes, and terrain data |
| `rustudio-fonts` | The built-in fonts and icons, and the test that they cover every character in the UI |
| `rustudio-physics` | Rigid bodies, collisions, queries, and humanoid physics |
| `rustudio-render` | Rendering, shaders, lighting, skinning, and world-space GUIs |
| `rustudio-reshade-fx` | The ReShade FX compiler: `.fx` effect files to WGSL (no GPU code) |
| `rustudio-engine` | Luau APIs, simulation, replication, GUIs, avatar, and audio |
| `rustudio-luau-analysis` | Native Luau type checker, Roblox class bindings and editor queries |
| `rustudio-player` | Play and Run, game input, the game menu, and the standalone window |
| `rustudio-net` | Team Create connections and live synchronization |
| `rustudio-account` | Sign-in, avatars, asset access, and publishing |

Build the standalone player with `cargo build -p rustudio-player`.
Use `cargo check --workspace --all-targets` and `cargo test --workspace` to check the full workspace.

## Script type checking

The native editor runs Luau Analysis on a worker in `src/script_editor/luau.rs`.
The worker caches the last checked script and discards results for obsolete
edits. It uses the API dump for class inheritance, primitive properties and
class results. Literal class names in `Instance.new`, `GetService` and `IsA`
participate in Luau inference. Method parameters and unmodeled datatypes
remain permissive. Luau checks one document at a time. Rustudio still handles
ModuleScript exports, Explorer paths, plugins and API documentation.
WebAssembly uses the local editor analysis only.

On native builds, **Studio Settings → rustudio → Script Editor → Advanced
Luau analysis** controls the worker. It defaults to on. Set
`RUSTUDIO_LUAU_ANALYSIS=off` to force local analysis for a run. Closing a
script tab drops its buffer and retires the worker after its current query.
The next request starts a new worker. Turning the option off also clears
pending results and refreshes local diagnostics in open tabs.

While typing a member name, the editor filters the existing list or reuses
the pending request. Changes outside the prefix or to the place invalidate
that list. Diagnostics still check the full source after typing pauses.
Run `cargo test --release --locked -p rustudio --lib benchmark_luau_member_edits -- --ignored --nocapture`
to measure the first request and subsequent prefix edits on a large script.

Update `vendor/luau-analysis` with `vendor/luau0-src` so Luau's headers and
linked libraries agree. Run `cargo test --locked -p rustudio-luau-analysis`
and `cargo test --locked --lib -- script_editor::` to check both layers.

## Build profiles

| For | Command |
|---|---|
| Focused tests while you work | `cargo test --profile quick -p CRATE --lib NAME` |
| A binary to try out | `cargo build --profile agent` (`target/agent/rustudio`) |
| Benchmarks and installs | `cargo build --release` |

`quick` compiles the workspace's crates without optimisation or debug info.
Tests run slower than in the default profile, and a backtrace names functions
but not lines. The panic message itself still has the file and line. A few
Play tests depend on real time and can fail in `quick`, mostly when the whole
`rustudio-player` suite runs at once: run whole suites, and any test that only
fails in `quick`, without `--profile quick`.

Both `quick` and `agent` reuse what the last build compiled. That only works
while `CARGO_INCREMENTAL=0` is not set, and while each line of work keeps its
own target directory and build folder. Cargo goes by file times, so a new
checkout, or a copy that brings its file times along, rebuilds every crate in
the workspace and `vendor/`. Update a build folder by content instead:

```sh
rsync -rlp --checksum --delete --exclude=/target --exclude=/.git ./ HOST:BUILD_FOLDER/
```

## Source paths

| Path | What it does |
|---|---|
| `crates/rustudio-core/src/doc.rs` | the document: DOM, undo/redo, copy/paste, group, file I/O |
| `crates/rustudio-render/src/render.rs`, `crates/rustudio-render/src/shader.wgsl` | wgpu renderer (offscreen MSAA texture shown in egui) |
| `crates/rustudio-render/src/scene.rs` | turns parts and Lighting into draw data |
| `src/viewport.rs` | camera input, picking, selection boxes, gizmos |
| `src/play_tools.rs` | the editing tools during Play: put away at Play, back at Stop, one set of drags and selection per client view |
| `src/explorer.rs`, `src/properties.rs` | the Explorer and Properties panels |
| `src/app.rs` | menus, toolbar, shortcuts, docking, screenshot harness |
| `src/account_ui.rs` | the account window (background threads) |
| `src/selftest.rs` | `--self-test` scripted input driver |
| `crates/rustudio-engine/src/runtime.rs`, `crates/rustudio-engine/src/ltypes.rs` | Luau runtime: Instance API, signals, scheduler; Roblox datatypes |
| `crates/rustudio-player/src/play.rs`, `crates/rustudio-physics/src/physics.rs` | Play / Run / Stop, character, physics; `physics::move_humanoid` is the Humanoid controller (floor rays, hip spring, body box) |
| `crates/rustudio-player/src/editor_edits.rs` | the editor's changes to a Play view's copy of a DataModel, applied to the live one |
| `src/script_editor.rs` | script tabs: highlighting, line numbers, syntax check |
| `crates/rustudio-engine/src/replicate.rs` | server → client copy and per-frame replication |
| `crates/rustudio-engine/src/rig.rs`, `crates/rustudio-engine/src/avatar.rs` | R15 / R6 rigs, posing from Motor6D.Transform, states; avatar loading and dressing |
| `crates/rustudio-core/src/authority.rs` | Workspace.AuthorityMode: the five settings Server needs, set together in Properties and forced on in Play |
| `crates/rustudio-core/src/fixed_sim.rs`, `crates/rustudio-player/src/play_fixed_sim.rs` | the fixed simulation: the 60 Hz clock, and Play's frame of simulation frames (BindToAnimation / BindToSimulation, the Humanoids, four world ticks each) |
| `crates/rustudio-engine/src/sim_access.rs` | what a simulation callback may touch: the API dump's SimulationAccess / ThreadSafety and Studio's two messages |
| `crates/rustudio-engine/src/input_stream.rs`, `crates/rustudio-engine/src/prediction.rs` | Server Authority: the client's inputs, ControlStates and camera reaching the server each simulation frame; GetPredictionStatus / SetPredictionMode |
| `crates/rustudio-engine/src/stitch.rs` | Server Authority: keys for instances made in simulation callbacks; replicate.rs `stitch_arrive` makes the client's one the server's copy |
| `crates/rustudio-core/src/default_scripts.rs` | Roblox's default player / character scripts, read from the Studio install at Play |
| `crates/rustudio-core/src/mesh.rs`, `crates/rustudio-core/src/texture.rs`, `crates/rustudio-core/src/assets.rs` | mesh parsing (Roblox mesh 1–7, OBJ), PNG/JPEG/DDS, asset download and cache, clothing |
| `crates/rustudio-engine/src/runtime_ext.rs`, `crates/rustudio-engine/src/library.luau` | engine members beyond the core API (ClickDetector, Sound, Mouse, tags, raycasts…) and services written in Luau (TweenService, Debris, DataStores…) |
| `crates/rustudio-player/src/play_game.rs` | in-game interaction in Play: clicks, chat, tools and hotbar, explosions, sounds, NPC MoveTo |
| `crates/rustudio-core/src/terrain.rs`, `crates/rustudio-engine/src/audio.rs` | voxel terrain (SmoothGrid) decoding and meshing; sound playback (rodio) |
| `crates/rustudio-engine/src/microphone.rs`, `crates/rustudio-engine/src/voice_stream.rs`, `crates/rustudio-engine/src/opus.rs` | the microphone and when it may be open; voice packets, jitter and clock differences; the Opus codec and .opus files |
| `crates/rustudio-engine/src/domains/media_voice.rs`, `crates/rustudio-player/src/play_voice.rs`, `crates/rustudio-player/src/microphone_ui.rs` | AudioDeviceInput, VoiceChatService's default voice and who hears whom; the server passing voices on; the question and the button over the game |
| `crates/rustudio-engine/src/audio_web.rs`, `crates/rustudio-engine/src/audio_stream.rs`, `crates/rustudio-engine/src/domains/media_web.rs` | sound in the browser: which sounds the browser plays itself and the streams for the rest; when a stream's blocks play; decoding in slices |
| `crates/rustudio-core/src/bench.rs` | frame-time measurement and the section timers |
| `crates/rustudio-engine/src/gui.rs`, `crates/rustudio-engine/src/gui_walk.rs`, `crates/rustudio-engine/src/gui_input.rs` | GUIs: fonts, images, rich text; layout and drawing of one GUI; placing GUIs on screen / surfaces / billboards and the mouse and keyboard |
| `crates/rustudio-core/src/fbx.rs` | binary FBX reader and the Roblox-style import for `LoadAsset` |
| `crates/rustudio-core/src/devices.rs`, `crates/rustudio-player/src/device_view.rs`, `crates/rustudio-player/src/touch.rs`, `crates/rustudio-player/src/virtual_pad.rs`, `src/device_sim/` | the Device Simulator: Studio's devices and their input, where the device screen sits in the view, the mouse as a finger, the virtual controller's key map, the editor's simulator state and panels |
| `crates/rustudio-account` | the Roblox session (cookie, keyring, CSRF), profile and avatar, experiences, downloads, publishing |

