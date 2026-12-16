# Rustudio Web

Rustudio compiles to `wasm32-unknown-unknown` (WebGPU / WebGL2) and runs in desktop and mobile browsers, including iOS Safari and Android Chrome.

- **Hosted instance:** <https://web.rustudio.org>
- **Self-hosted release:** download `rustudio-web.tar.gz` from [GitHub Releases](https://github.com/rustudio-org/rustudio/releases)

## Quick Start (Self-Hosting from Release)

Requirements: **Node.js 20+**, **Python 3** (optional: `python3-pil` for smaller PBR material textures).

```bash
tar -xzf rustudio-web.tar.gz
cd rustudio-web
./start.sh
```

On first run, `./start.sh` downloads Roblox Studio's built-in content directly from Roblox's CDN (`setup.rbxcdn.com`) into `./studio-packs/` (no Roblox assets are committed to git or shipped in GitHub Releases) and starts `scripts/serve-web.mjs` on `http://127.0.0.1:8088`.

## Building from Source

Building Luau for `wasm32-unknown-unknown` requires [wasi-sdk](https://github.com/WebAssembly/wasi-sdk/releases) installed at `~/.local/wasi-sdk` (or `WASI_SDK_PATH`).

```bash
rustup target add wasm32-unknown-unknown
cargo install trunk --locked   # or download trunk v0.22.2 binary

# Build Studio packs once (fetches from setup.rbxcdn.com if not installed locally)
python3 scripts/build-web-bundle.py --fetch

# Build release WASM + pre-compressed .br/.gz outputs
scripts/build-web-release.sh

# Serve locally on http://127.0.0.1:8088
node scripts/serve-web.mjs
```

## Sign-in Modes

The Account popover adapts automatically based on where Rustudio Web is hosted:

| Environment | Sign-in behavior |
| :--- | :--- |
| **Local / LAN / Tailscale** (`serve-web.mjs` on same network) | `.ROBLOSECURITY` cookie **and** Quick Sign-in (`Sign in with your browser`). |
| **Public hosted site** (e.g. `web.rustudio.org` with `/__rbx/` proxy) | `.ROBLOSECURITY` cookie sign-in (Roblox's Quick Sign-in enforces same-network IP matching and cannot be proxied remotely). |

## Production Architecture (`web.rustudio.org`)

- **Cloudflare Worker (`proxy/`):** Mounts `web.rustudio.org/__rbx/*`, `/__rbx_health`, and `/__diag` across Cloudflare's global edge with 24h edge caching for unauthenticated `*.rbxcdn.com` assets. Never logs or stores `.ROBLOSECURITY` cookies.
- **Origin VPS + Cloudflare Tunnel (`cloudflared`):** Serves `dist/`, `studio-packs/`, and the hardened Team Create WebSocket-to-UDP relay (`wss://web.rustudio.org/__tc_udp` -> Roblox `128.116.0.0/16` UDMUX only, with `Origin` allowlist + per-IP/global socket caps). Zero open inbound HTTP/HTTPS/UDP ports.
- **Web updates** use `tools/web/deploy-vps.sh --local rustudio-web` or `--release vX.Y.Z`. Static files go live from disk. With the split router active, changes to the web server, Team Create or Roblox WebSocket modules restart only `rustudio-web.service`. This can interrupt Team Create. On a combined server the script stages changes without an automatic restart. Use `--restart` to apply staged code explicitly or `--no-restart` to defer it.

## Separate MCP service on the Ubuntu VPS

The default self-hosted server still embeds MCP. The optional split layout keeps the existing Cloudflare Tunnel origin at `127.0.0.1:8088`. A dedicated HAProxy process routes MCP HTTP, WebSockets, health, OAuth and discovery requests to `rustudio-mcp.service` on loopback port 8090. Everything else goes to `rustudio-web.service` on loopback port 8089. Public URLs and client settings stay the same.

### One-time migration

Use the existing `rustudio` account and web unit, Node 22 and the Ubuntu HAProxy package. Run from a fresh checkout as root on the VPS. For an extracted web release use `units=services` instead. The templates assume `web.rustudio.org` and the original state file at `/var/lib/rustudio-web/mcp-state.json`. Transfer any custom MCP origin, allowlist or connection limits to the MCP unit before starting it.

Stage the files without starting either new service. The web directory needs the version of `serve-web.mjs` that supports `MCP_EMBEDDED=0`. These commands leave the current web build and Studio packs in place.

```bash
set -e
units=tools/web/services
haproxy -c -f "$units/router.cfg"
node --check scripts/serve-mcp.mjs
node --check scripts/mcp-relay.mjs
node --check scripts/serve-web.mjs
install -d /opt/rustudio-mcp /etc/rustudio /etc/systemd/system/rustudio-web.service.d
install -m 0644 scripts/{serve-mcp,mcp-relay}.mjs /opt/rustudio-mcp/
install -m 0644 scripts/{serve-web,mcp-relay,tc-udp-relay,rbx-ws-relay}.mjs /opt/rustudio-web/scripts/
install -m 0644 "$units/router.cfg" /etc/rustudio/
install -m 0644 "$units"/rustudio-{router,mcp}.service /etc/systemd/system/
```

Schedule a maintenance window for the following step. Stopping the combined process disconnects active MCP and Team Create sockets once. Stop it before starting MCP so the two processes never write the same state file concurrently.

```bash
test -s /var/lib/rustudio-web/mcp-state.json
systemctl stop rustudio-web.service
cp -a /var/lib/rustudio-web/mcp-state.json /var/lib/rustudio-web/mcp-state.before-split.json
install -m 0644 "$units/split-web.conf" /etc/systemd/system/rustudio-web.service.d/
systemctl daemon-reload
systemctl enable rustudio-mcp.service rustudio-router.service
systemctl start rustudio-mcp.service rustudio-web.service rustudio-router.service
curl -fsS --retry 5 --retry-connrefused http://127.0.0.1:8088/__health
curl -fsS --retry 5 --retry-connrefused http://127.0.0.1:8088/__mcp_health
curl -fsS https://web.rustudio.org/.well-known/oauth-authorization-server
```

For rollback, stop and disable the router and standalone relay before restoring the original web unit. The embedded relay will load the latest state.

```bash
systemctl disable --now rustudio-router.service rustudio-mcp.service
rm -f /etc/systemd/system/rustudio-web.service.d/split-web.conf
systemctl daemon-reload
systemctl restart rustudio-web.service
```

### Subsequent updates

Web deploys never replace the files under `/opt/rustudio-mcp` or restart the router. For a deliberate MCP upgrade, install the two MCP modules there from the new release and restart `rustudio-mcp.service` during a maintenance window. That restart disconnects MCP clients. For routing changes, validate the config and use `systemctl reload rustudio-router.service` to let existing connections drain.

Run `node --test scripts/mcp-split.test.mjs` with Node 22+ and HAProxy on PATH to exercise the split locally on temporary loopback ports. The test keeps a streaming tool call open across a web restart and issues a second call on the original WebSocket.
