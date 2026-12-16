#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.local/bin:$PATH"

# Fast optimized web build for local / Tailscale iteration:
# - Uses [profile.web-fast] (release opt-level=3, incremental, 256 CGUs, no LTO)
# - Skips slow Binaryen wasm-opt (trunk without --release)
# - Pre-compresses with fast Brotli (-q 4) in parallel
trunk build --cargo-profile web-fast

pids=()
for f in dist/*.wasm dist/*.js dist/*.html; do
  [[ -f "$f" ]] || continue
  rm -f "$f.gz"
  brotli -f -q 4 -o "$f.br" "$f" &
  pids+=($!)
done
for pid in "${pids[@]}"; do
  wait "$pid"
done

ls -lh dist/*.wasm dist/*.wasm.br
