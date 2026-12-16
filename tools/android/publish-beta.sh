#!/usr/bin/env bash
# Builds (unless --skip-build) and publishes a signed Android beta APK +
# latest.json update manifest to web.rustudio.org (/opt/rustudio-web/android/).

# Usage:
#   ./tools/android/publish-beta.sh --notes "Keyboard & updater fixes"
#   ./tools/android/publish-beta.sh --no-bump --notes "Rebuild current build"
#   ./tools/android/publish-beta.sh --skip-build --notes "Upload existing APK"
set -euo pipefail

cd "$(dirname "$0")/../.."
ROOT=$(pwd)

SSH_HOST="${RUSTUDIO_WEB_HOST:-rustudio-web}"
REMOTE_DIR="${RUSTUDIO_ANDROID_REMOTE_DIR:-/opt/rustudio-web/android}"
BASE_URL="${RUSTUDIO_ANDROID_BASE_URL:-https://web.rustudio.org/android}"
NOTES=""
BUMP=1
SKIP_BUILD=0
ABI="arm64-v8a"
BUILD_FLAG="--arm64"

while [ "$#" -gt 0 ]; do
    case "$1" in
        --notes)
            shift
            NOTES="${1:?missing notes text}"
            ;;
        --no-bump)
            BUMP=0
            ;;
        --skip-build)
            SKIP_BUILD=1
            BUMP=0
            ;;
        --universal)
            ABI="universal"
            BUILD_FLAG="--universal"
            ;;
        --host)
            shift
            SSH_HOST="${1:?missing ssh host}"
            ;;
        *)
            echo "unknown option: $1" >&2
            exit 2
            ;;
    esac
    shift
done

BUILD_NUM_FILE="$ROOT/tools/android/.build-number"
CUR_BUILD=0
if [ -f "$BUILD_NUM_FILE" ]; then
    CUR_BUILD=$(tr -dc '0-9' < "$BUILD_NUM_FILE")
    CUR_BUILD="${CUR_BUILD:-0}"
fi
if [ "$BUMP" -eq 1 ]; then
    CUR_BUILD=$((CUR_BUILD + 1))
    printf '%s\n' "$CUR_BUILD" > "$BUILD_NUM_FILE"
elif [ "$CUR_BUILD" -le 0 ]; then
    CUR_BUILD=1
    printf '%s\n' "$CUR_BUILD" > "$BUILD_NUM_FILE"
fi

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
CORE_VERSION="${VERSION%%[-+]*}"
IFS='.' read -r V_MAJ V_MIN V_PAT <<< "${CORE_VERSION:-0.10.1}"
VERSION_CODE=$(( ${V_MAJ:-0} * 10000000 + ${V_MIN:-0} * 100000 + ${V_PAT:-0} * 1000 + ${CUR_BUILD:-1} ))

if [ "$SKIP_BUILD" -eq 0 ]; then
    ANDROID_VERSION_CODE="$VERSION_CODE" ./tools/android/build-apk.sh "$BUILD_FLAG"
fi

APK_LOCAL="$ROOT/target/android/rustudio-${VERSION}-${ABI}.apk"
if [ ! -f "$APK_LOCAL" ]; then
    echo "APK not found: $APK_LOCAL" >&2
    exit 1
fi

SHA256=$(sha256sum "$APK_LOCAL" | awk '{print $1}')
SIZE=$(stat -c '%s' "$APK_LOCAL")
REMOTE_NAME="rustudio-${VERSION}-b${CUR_BUILD}-${ABI}.apk"
MANIFEST_LOCAL="$ROOT/target/android/latest.json"

python3 - "$MANIFEST_LOCAL" "$VERSION" "$VERSION_CODE" "$NOTES" "$ABI" "$REMOTE_NAME" "$BASE_URL/$REMOTE_NAME" "$SHA256" "$SIZE" <<'PY'
import json, sys, datetime
out, version, vcode, notes, abi, name, url, sha, size = sys.argv[1:]
doc = {
    "version": version,
    "version_code": int(vcode),
    "published_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "notes": notes,
    "page": url,
    "apks": {
        abi: {
            "name": name,
            "url": url,
            "sha256": sha,
            "size": int(size),
        }
    },
}
with open(out, "w", encoding="utf-8") as f:
    json.dump(doc, f, indent=2)
    f.write("\n")
PY

echo "==> Uploading $REMOTE_NAME ($SIZE bytes, sha256=${SHA256:0:12}…) to $SSH_HOST:$REMOTE_DIR"
ssh -o BatchMode=yes "$SSH_HOST" "mkdir -p '$REMOTE_DIR' && chown rustudio:rustudio '$REMOTE_DIR'"
scp -o BatchMode=yes "$APK_LOCAL" "$SSH_HOST:$REMOTE_DIR/$REMOTE_NAME.tmp"
scp -o BatchMode=yes "$MANIFEST_LOCAL" "$SSH_HOST:$REMOTE_DIR/latest.json.tmp"
ssh -o BatchMode=yes "$SSH_HOST" "
    mv '$REMOTE_DIR/$REMOTE_NAME.tmp' '$REMOTE_DIR/$REMOTE_NAME' &&
    mv '$REMOTE_DIR/latest.json.tmp' '$REMOTE_DIR/latest.json' &&
    chown rustudio:rustudio '$REMOTE_DIR/$REMOTE_NAME' '$REMOTE_DIR/latest.json' &&
    chmod 0644 '$REMOTE_DIR/$REMOTE_NAME' '$REMOTE_DIR/latest.json' &&
    ls -1t '$REMOTE_DIR'/rustudio-*.apk 2>/dev/null | tail -n +4 | xargs -r rm -f
"

echo "==> Published!"
echo "    Manifest: $BASE_URL/latest.json"
echo "    APK URL:  $BASE_URL/$REMOTE_NAME"
echo "    Version:  $VERSION (version_code=$VERSION_CODE)"
