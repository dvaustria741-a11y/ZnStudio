#!/usr/bin/env bash
# Deploy or update Rustudio Web on an Ubuntu VPS (Vultr / Hetzner / DO / Linode)
# behind Cloudflare Tunnel.

# Usage:
#   # Push the locally built dist/ + scripts/ to an SSH host (e.g. `rustudio-web`):
#   tools/web/deploy-vps.sh --local rustudio-web [--with-packs]

#   # Pull an official GitHub Release locally, pre-upload dist/ to R2, then deploy via SSH:
#   tools/web/deploy-vps.sh --release-remote rustudio-web v0.11.4

#   # Or run directly on the VPS to pull an official GitHub Release tarball:
#   sudo tools/web/deploy-vps.sh --release v0.11.4
set -euo pipefail

REPO="${RUSTUDIO_GITHUB_REPO:-rustudio-org/rustudio}"
INSTALL_DIR="${RUSTUDIO_WEB_DIR:-/opt/rustudio-web}"

usage() {
  cat <<EOF
Usage:
  $0 --local <ssh-host> [--with-packs] [--restart | --no-restart]
  $0 --release-remote <ssh-host> <tag> [--restart | --no-restart]
  $0 --release <tag> [--restart | --no-restart]   (run on the VPS as root)

Only web server changes restart a split web service. The router and dedicated
MCP service are never restarted. On an older combined server, changes are staged
until an explicit --restart, which will disconnect MCP clients. See docs/WEB.md.
EOF
  exit 2
}

# Run the same checks for SSH uploads and release installs. Only hash modules
# the web service uses in split mode. The live MCP code is in /opt/rustudio-mcp.
web_hash() {
  (cd "$1/scripts" && sha256sum serve-web.mjs tc-udp-relay.mjs rbx-ws-relay.mjs) 2>/dev/null || true
}

finish_deploy() {
  local dir="$1" mode="$2" before="$3"
  if [[ "$mode" == auto && "$before" != "$(web_hash "$dir")" ]]; then
    if systemctl is-active --quiet rustudio-router.service; then
      mode=always
    else
      echo "Web scripts staged. No active split router; skipping automatic restart to preserve MCP sessions." >&2
    fi
  fi
  if [[ "$mode" == always ]]; then
    systemctl restart rustudio-web.service
  else
    systemctl is-active --quiet rustudio-web.service || systemctl start rustudio-web.service
  fi
  curl -fsS --retry 5 --retry-connrefused --retry-delay 1 http://127.0.0.1:8088/__health
}

[[ $# -ge 2 ]] || usage
MODE="$1"
shift

case "$MODE" in
  --local)
    HOST="$1"
    shift
    WITH_PACKS=0
    RESTART_MODE="auto"
    while [[ $# -gt 0 ]]; do
      case "$1" in
        --with-packs) WITH_PACKS=1 ;;
        --restart) RESTART_MODE="always" ;;
        --no-restart) RESTART_MODE="never" ;;
        *) usage ;;
      esac
      shift
    done

    ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
    [[ -f "$ROOT/dist/index.html" ]] || { echo "error: $ROOT/dist/index.html missing; run scripts/build-web-release.sh first" >&2; exit 1; }

    # Pre-populate Cloudflare R2 before swapping index.html on the VPS so
    # Cloudflare edge PoPs pull the new WASM/JS directly from R2 instead of
    # hitting the origin tunnel. Set R2_UPLOAD=0 to skip.
    if [[ "${R2_UPLOAD:-1}" != "0" && -f "$ROOT/tools/web/upload-r2.py" ]]; then
      if [[ -n "${CLOUDFLARE_API_TOKEN:-}" || -n "${CLOUDFLARE_R2_TOKEN:-}" || -f "$HOME/.config/.wrangler/config/default.toml" ]]; then
        echo "==> Uploading dist/ static assets to Cloudflare R2"
        python3 "$ROOT/tools/web/upload-r2.py" --dist "$ROOT/dist" --skip-existing
        if [[ "$WITH_PACKS" -eq 1 && -f "$ROOT/web/studio-boot.pack.gz" ]]; then
          echo "==> Uploading Studio packs to Cloudflare R2"
          python3 "$ROOT/tools/web/upload-r2.py" --packs "$ROOT/web" --skip-existing
        fi
      fi
    fi

    BEFORE_MJS_HASH="$(ssh -o BatchMode=yes "$HOST" "bash -se" <<EOF
$(declare -f web_hash)
web_hash $(printf '%q' "$INSTALL_DIR")
EOF
)"

    echo "==> Syncing scripts/ to ${HOST}:${INSTALL_DIR}/scripts/"
    rsync -az --delete \
      "$ROOT/scripts/serve-web.mjs" \
      "$ROOT/scripts/tc-udp-relay.mjs" \
      "$ROOT/scripts/mcp-relay.mjs" \
      "$ROOT/scripts/rbx-ws-relay.mjs" \
      "$ROOT/web/mobile.html" \
      "${HOST}:${INSTALL_DIR}/scripts/"

    echo "==> Syncing dist/ (excluding studio packs) to ${HOST}:${INSTALL_DIR}/dist/"
    rsync -az --delete \
      --exclude='studio-*.pack.gz' \
      --exclude='DataModelPatch.rbxm' \
      --exclude='rbx-assets' \
      --exclude='*.tar.gz' \
      --exclude='.trunk-lock' \
      "$ROOT/dist/" "${HOST}:${INSTALL_DIR}/dist/"

    if [[ "$WITH_PACKS" -eq 1 ]]; then
      echo "==> Syncing Studio packs from web/ to ${HOST}:${INSTALL_DIR}/studio-packs/"
      rsync -az --delete \
        "$ROOT/web/studio-boot.pack.gz" \
        "$ROOT/web/studio-extra.pack.gz" \
        "$ROOT/web/studio-coreui.pack.gz" \
        "$ROOT/web/DataModelPatch.rbxm" \
        "$ROOT/web/rbx-assets" \
        "${HOST}:${INSTALL_DIR}/studio-packs/"
    fi

    ssh -o BatchMode=yes "$HOST" "bash -se" <<EOF
$(declare -f web_hash finish_deploy)
chown -R rustudio:rustudio $(printf '%q' "$INSTALL_DIR")
finish_deploy $(printf '%q ' "$INSTALL_DIR" "$RESTART_MODE" "$BEFORE_MJS_HASH")
EOF
    echo "==> Deployed successfully to ${HOST}"
    ;;

  --release-remote)
    [[ $# -ge 2 ]] || usage
    HOST="$1"
    TAG="$2"
    shift 2
    EXTRA_FLAGS=()
    while [[ $# -gt 0 ]]; do
      case "$1" in
        --restart|--no-restart) EXTRA_FLAGS+=("$1") ;;
        *) usage ;;
      esac
      shift
    done

    ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
    if [[ "${R2_UPLOAD:-1}" != "0" && -f "$ROOT/tools/web/upload-r2.py" ]]; then
      if [[ -n "${CLOUDFLARE_API_TOKEN:-}" || -n "${CLOUDFLARE_R2_TOKEN:-}" || -f "$HOME/.config/.wrangler/config/default.toml" ]]; then
        TMP="$(mktemp -d)"
        trap 'rm -rf "$TMP"' EXIT
        BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
        echo "==> Downloading rustudio-web.tar.gz and SHA256SUMS for ${TAG} (for R2 pre-upload)"
        curl -fsSL "${BASE_URL}/rustudio-web.tar.gz" -o "${TMP}/rustudio-web.tar.gz"
        curl -fsSL "${BASE_URL}/SHA256SUMS" -o "${TMP}/SHA256SUMS"
        (cd "$TMP" && grep 'rustudio-web.tar.gz' SHA256SUMS | sha256sum -c -)
        mkdir -p "${TMP}/stage"
        tar -xzf "${TMP}/rustudio-web.tar.gz" -C "${TMP}/stage"
        echo "==> Uploading ${TAG} dist/ static assets to Cloudflare R2"
        python3 "$ROOT/tools/web/upload-r2.py" --dist "${TMP}/stage/rustudio-web/dist" --skip-existing
      fi
    fi

    echo "==> Deploying ${TAG} on ${HOST}"
    ssh -o BatchMode=yes "$HOST" \
      "RUSTUDIO_GITHUB_REPO=$(printf '%q' "$REPO") RUSTUDIO_WEB_DIR=$(printf '%q' "$INSTALL_DIR") bash -s -- --release $(printf '%q ' "$TAG" "${EXTRA_FLAGS[@]}")" \
      < "$ROOT/tools/web/deploy-vps.sh"
    echo "==> Deployed ${TAG} successfully to ${HOST}"
    ;;

  --release)
    TAG="$1"
    shift
    RESTART_MODE="auto"
    while [[ $# -gt 0 ]]; do
      case "$1" in
        --restart) RESTART_MODE="always" ;;
        --no-restart) RESTART_MODE="never" ;;
        *) usage ;;
      esac
      shift
    done
    TMP="$(mktemp -d)"
    trap 'rm -rf "$TMP"' EXIT

    BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
    echo "==> Downloading rustudio-web.tar.gz and SHA256SUMS for ${TAG}"
    curl -fsSL "${BASE_URL}/rustudio-web.tar.gz" -o "${TMP}/rustudio-web.tar.gz"
    curl -fsSL "${BASE_URL}/SHA256SUMS" -o "${TMP}/SHA256SUMS"

    echo "==> Verifying SHA-256 checksum"
    (cd "$TMP" && grep 'rustudio-web.tar.gz' SHA256SUMS | sha256sum -c -)

    echo "==> Extracting release into staging dir"
    mkdir -p "${TMP}/stage"
    tar -xzf "${TMP}/rustudio-web.tar.gz" -C "${TMP}/stage"
    SRC="${TMP}/stage/rustudio-web"
    [[ -d "${SRC}/dist" && -d "${SRC}/scripts" ]] || { echo "error: unexpected archive layout" >&2; exit 1; }

    BEFORE_MJS_HASH="$(web_hash "$INSTALL_DIR")"

    echo "==> Swapping dist/ and scripts/ (preserving studio-packs/)"
    rm -rf "${INSTALL_DIR}/dist.new" "${INSTALL_DIR}/scripts.new"
    cp -a "${SRC}/dist" "${INSTALL_DIR}/dist.new"
    cp -a "${SRC}/scripts" "${INSTALL_DIR}/scripts.new"
    chown -R rustudio:rustudio "${INSTALL_DIR}/dist.new" "${INSTALL_DIR}/scripts.new"

    rm -rf "${INSTALL_DIR}/dist.prev" "${INSTALL_DIR}/scripts.prev"
    [[ -d "${INSTALL_DIR}/dist" ]] && mv "${INSTALL_DIR}/dist" "${INSTALL_DIR}/dist.prev"
    [[ -d "${INSTALL_DIR}/scripts" ]] && mv "${INSTALL_DIR}/scripts" "${INSTALL_DIR}/scripts.prev"
    mv "${INSTALL_DIR}/dist.new" "${INSTALL_DIR}/dist"
    mv "${INSTALL_DIR}/scripts.new" "${INSTALL_DIR}/scripts"

    finish_deploy "$INSTALL_DIR" "$RESTART_MODE" "$BEFORE_MJS_HASH"
    rm -rf "${INSTALL_DIR}/dist.prev" "${INSTALL_DIR}/scripts.prev"
    echo "==> Updated ${INSTALL_DIR} to ${TAG}"
    ;;

  *)
    usage
    ;;
esac
