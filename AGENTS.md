# AGENTS.md

Notes for coding agents (and people) working on rustudio. The README covers
what the project is; this is how to find your way around and check your work.

## Build and test

For local agent iteration, prefer the fast incremental `agent` profile, scoped crate tests, and the concurrency-capped wrapper (`./tools/agent-cargo.sh`):

```sh
# focused tests while you work
./tools/agent-cargo.sh test --profile quick -p <crate> --lib <filter>
# a binary to try out: target/agent/rustudio
./tools/agent-cargo.sh build --profile agent --locked --bin rustudio
# every test; slow, and CI runs it on every pull request
./tools/agent-cargo.sh test --workspace
```

Run focused tests while you work, and the full suite when a change reaches
across crates. Reserve `--release` (`./tools/agent-cargo.sh build --release --locked --bin rustudio`)
for performance benchmarking (`--bench`), release verification, and installs.
To keep rebuilds short:

- Don't set `CARGO_INCREMENTAL=0` on your own machine.
- Keep one target directory and one build folder for each line of work, and
  never set `CARGO_TARGET_DIR` under `/tmp` (RAM-backed `tmpfs`).
- Copy sources to a build machine by content, not by file time: new file
  times rebuild every crate in the workspace and `vendor/`
  ([docs/DEVELOPING.md](docs/DEVELOPING.md#build-profiles) has the command).

The workspace is the app (`src/`) plus `crates/rustudio-account` (Roblox
session, downloads, publishing) and `crates/rustudio-net` (Team Create /
network protocol). Crates in `vendor/` are third-party; change them only
when there is no way around it.

### iPhone and iPad on Linux

Run `./tools/ios/bundle-linux.sh` from this repository. It prints the verified
unsigned IPA path under `target/ios-linux/`. Keep that directory for cached
rebuilds. See
[tools/ios/README.md](tools/ios/README.md) for prerequisites, validation and
signing. The separate `tools/ios/bundle.sh` uses macOS and Xcode.

## Seeing a change work

Unit tests don't cover how things look or feel. rustudio has its own harness
for that, described in [docs/DEVELOPING.md](docs/DEVELOPING.md):

- `--screenshot out.png` draws a scene and saves the window.
- `place.rbxl --play --shots 2,5,10 --screenshot shot.png` plays a place and
  takes timed shots, with `--click`, `--type`, `--key`, `--wheel` and
  `--luau client|server file.luau@T` to drive it.
- `--self-test out.json` drives the editor with scripted input.
- `--bench out.json` measures frame times and the slowest Lua and engine calls.
- `--stats place.rbxl` lists what's in a place.

Look at the screenshots you take. A test that passes while the picture is
wrong isn't a fix.

## Where things are

[docs/DEVELOPING.md](docs/DEVELOPING.md) maps each workspace crate to its responsibilities and lists the main source files.
The rest of `docs/`:

- [docs/ENGINE-GAPS.md](docs/ENGINE-GAPS.md): engine API that's still missing,
  measured by playing real places.
- [docs/UI-PARITY.md](docs/UI-PARITY.md), [docs/MATERIALS.md](docs/MATERIALS.md):
  matching Studio's editor UI and materials.
- [docs/TEAMCREATE.md](docs/TEAMCREATE.md), [docs/AUTH.md](docs/AUTH.md):
  Team Create and sign-in.
- `checks/parity/`: per-area notes and results comparing rustudio with Studio.

## How changes should look

- The goal is to behave like Roblox Studio. When you change a behaviour or a
  number, document what it's based on (Studio's observed behaviour, the API
  dump, or a measurement) or mark it as an estimate.
- New tuning values go in `crates/rustudio-core/src/mech.rs`, not as constants
  scattered in the code.
- Engine API is checked against Roblox's real API (`api-dump.json`). Only add
  members Roblox actually has, and update docs/ENGINE-GAPS.md when you close
  a gap.
- Keep a change to one thing, match the style of the surrounding code, and
  add a test for a bug fix where it's practical.
