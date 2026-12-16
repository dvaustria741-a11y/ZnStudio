#!/usr/bin/env bash
# Package a clean, copyright-free `rustudio-web.tar.gz` release archive from `dist/`.

# Usage:
#   tools/web/package.sh [dist-dir] [output-tar-gz]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
DIST_DIR="${1:-$ROOT/dist}"
OUT_ARCHIVE="${2:-$ROOT/dist/rustudio-web.tar.gz}"

[[ -f "$DIST_DIR/index.html" ]] || { echo "error: $DIST_DIR/index.html not found; run trunk build --release first" >&2; exit 1; }

# Ensure pre-compressed .br and .gz variants exist for WASM, JS, and HTML
for f in "$DIST_DIR"/*.wasm "$DIST_DIR"/*.js "$DIST_DIR"/*.html; do
  [[ -f "$f" ]] || continue
  [[ -f "$f.br" ]] || brotli -f -q 6 -o "$f.br" "$f"
  [[ -f "$f.gz" ]] || gzip -f -9 -c "$f" > "$f.gz"
done

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
PKG="$STAGE/rustudio-web"
mkdir -p "$PKG/dist" "$PKG/scripts"

# Copy compiled web artifacts, explicitly excluding any local Studio packs
rsync -a \
  --exclude='studio-*.pack.gz' \
  --exclude='DataModelPatch.rbxm' \
  --exclude='rbx-assets' \
  --exclude='*.tar.gz' \
  --exclude='.trunk-lock' \
  "$DIST_DIR/" "$PKG/dist/"

cp -r "$ROOT/tools/web/services" "$PKG/services"
cp "$ROOT/scripts/serve-mcp.mjs" "$PKG/scripts/"
cp "$ROOT/scripts/serve-web.mjs" "$PKG/scripts/"
cp "$ROOT/scripts/tc-udp-relay.mjs" "$PKG/scripts/"
cp "$ROOT/scripts/mcp-relay.mjs" "$PKG/scripts/"
cp "$ROOT/scripts/rbx-ws-relay.mjs" "$PKG/scripts/"
cp "$ROOT/scripts/build-web-bundle.py" "$PKG/scripts/"
cp "$ROOT/web/mobile.html" "$PKG/scripts/"
cp "$ROOT/LICENSE" "$PKG/LICENSE"

cat >"$PKG/start.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"

PACKS_DIR="${STUDIO_PACKS_DIR:-$PWD/studio-packs}"
if [[ ! -f "$PACKS_DIR/studio-boot.pack.gz" || ! -f "$PACKS_DIR/DataModelPatch.rbxm" ]]; then
  echo "==> Studio packs missing in $PACKS_DIR; fetching Roblox Studio content from setup.rbxcdn.com…"
  python3 scripts/build-web-bundle.py --fetch --out-dir "$PACKS_DIR"
fi

export STUDIO_PACKS_DIR="$PACKS_DIR"
export HOSTS="${HOSTS:-127.0.0.1}"
export PORT="${PORT:-8088}"
exec node scripts/serve-web.mjs
EOF
chmod +x "$PKG/start.sh"

cat >"$PKG/README-WEB.md" <<'EOF'
# Rustudio Web (Self-Hosted)

Run Rustudio in any modern desktop or mobile browser.

## Quick Start

Requires **Node.js 20+** and **Python 3** (optional: `python3-pil` for smaller material textures).

```bash
./start.sh
```

On first launch, `./start.sh` downloads Roblox Studio's built-in content directly from Roblox's CDN (`setup.rbxcdn.com`) into `./studio-packs/` and starts the local web server + Team Create UDP relay on `http://127.0.0.1:8088`.

## Environment Variables

| Variable | Default | Description |
| :--- | :--- | :--- |
| `HOSTS` | `127.0.0.1` | Comma-separated bind addresses (`0.0.0.0` for LAN) |
| `PORT` | `8088` | HTTP / WebSocket listen port |
| `MCP_EMBEDDED` | `1` | Set to `0` only behind a router sending MCP to a separate `scripts/serve-mcp.mjs` process. See `services/` and the project web guide for the VPS layout. |
| `STUDIO_PACKS_DIR` | `./studio-packs` | Directory containing `studio-*.pack.gz`, `DataModelPatch.rbxm`, `rbx-assets/` |
| `TC_RELAY_ALLOWED_ORIGINS` | *(empty)* | Comma-separated allowed `Origin` headers for `/__tc_udp` in production |
| `TC_RELAY_MAX_PER_IP` | `0` | Max concurrent Team Create sockets per IP (`0` = unlimited) |
| `TC_RELAY_MAX_CONNS` | `0` | Max total concurrent Team Create sockets (`0` = unlimited) |
EOF

# Verify archive contents & scripts before creating the tarball
node --check "$PKG/scripts/serve-mcp.mjs"
node --check "$PKG/scripts/serve-web.mjs"
node --check "$PKG/scripts/tc-udp-relay.mjs"
node --check "$PKG/scripts/mcp-relay.mjs"
node --check "$PKG/scripts/rbx-ws-relay.mjs"
python3 -B -m py_compile "$PKG/scripts/build-web-bundle.py"
rm -rf "$PKG/scripts/__pycache__"

if find "$PKG" \( -name 'studio-*.pack.gz' -o -name 'DataModelPatch.rbxm' -o -name 'rbx-assets' \) | grep -q .; then
  echo "error: Roblox Studio assets found inside staging dir!" >&2
  exit 1
fi
if ! ls "$PKG/dist/"*.wasm.br >/dev/null 2>&1; then
  echo "error: expected pre-compressed .wasm.br in $PKG/dist/" >&2
  exit 1
fi

mkdir -p "$(dirname "$OUT_ARCHIVE")"
tar -czf "$OUT_ARCHIVE" -C "$STAGE" rustudio-web

# Double-check final tarball listing
if tar -tzf "$OUT_ARCHIVE" | grep -qE 'studio-.*\.pack\.gz|DataModelPatch\.rbxm|rbx-assets/'; then
  echo "error: Roblox Studio assets leaked into $OUT_ARCHIVE!" >&2
  exit 1
fi

ls -lh "$OUT_ARCHIVE"
