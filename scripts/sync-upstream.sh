#!/usr/bin/env bash
# Sync rustudio-web with upstream rippelz/rustudio (https://github.com/rippelz/rustudio.git).

# Usage:
#   ./scripts/sync-upstream.sh              # fetch + merge upstream/main + check wasm32
#   ./scripts/sync-upstream.sh --check      # fetch + preview incoming commits without merging
#   ./scripts/sync-upstream.sh <ref>        # merge a specific upstream tag/branch (e.g. v0.8.0)

set -euo pipefail

cd "$(dirname "$0")/.."

UPSTREAM_URL="https://github.com/rippelz/rustudio.git"
if ! git remote get-url upstream >/dev/null 2>&1; then
    echo "Adding 'upstream' remote -> ${UPSTREAM_URL}"
    git remote add upstream "${UPSTREAM_URL}"
fi

echo "Fetching upstream..."
git fetch upstream --tags

if [[ "${1:-}" == "--check" ]]; then
    echo ""
    echo "Incoming commits from upstream/main:"
    git log --oneline HEAD..upstream/main
    echo ""
    echo "Files touched by upstream since last merge:"
    git diff --stat "$(git merge-base HEAD upstream/main)"..upstream/main | tail -n 20
    exit 0
fi

TARGET="${1:-upstream/main}"

if ! git diff --quiet || ! git diff --cached --quiet; then
    echo "ERROR: Working tree has uncommitted changes. Commit or stash first." >&2
    exit 1
fi

echo "Merging ${TARGET} into $(git rev-parse --abbrev-ref HEAD)..."
if ! git merge --no-edit "${TARGET}"; then
    echo ""
    echo "Merge paused on conflicts in:"
    git diff --name-only --diff-filter=U
    echo ""
    echo "Web/mobile adaptations live mostly in:"
    echo "  - crates/rustudio-web/, web/, scripts/"
    echo "  - src/wasm_stubs.rs, crates/rustudio-player/src/wasm_stubs.rs"
    echo "  - src/mobile_ui.rs, crates/rustudio-core/src/studio_vfs.rs"
    echo "Resolve conflicts, run 'git commit', then verify with:"
    echo "  cargo check --target wasm32-unknown-unknown --manifest-path crates/rustudio-web/Cargo.toml"
    exit 2
fi

echo "Checking wasm32-unknown-unknown build..."
cargo check --target wasm32-unknown-unknown --manifest-path crates/rustudio-web/Cargo.toml
echo "Sync complete! Run ./scripts/build-web-release.sh when ready to rebuild web/dist."
