#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.local/bin:$PATH"

trunk build --release

# Pre-compress WASM, JS, and HTML in parallel for instant Brotli / Gzip delivery
pids=()
for f in dist/*.wasm dist/*.js dist/*.html; do
  [[ -f "$f" ]] || continue
  brotli -f -q 6 -o "$f.br" "$f" &
  pids+=($!)
  gzip -f -9 -c "$f" > "$f.gz" &
  pids+=($!)
done
for pid in "${pids[@]}"; do
  wait "$pid"
done

ls -lh dist/*.wasm dist/*.wasm.br dist/*.wasm.gz
