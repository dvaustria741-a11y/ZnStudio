#!/usr/bin/env bash
# Concurrency-capped, low-priority Cargo wrapper for coding agents.
#
# Prevents parallel agent sessions from oversubscribing CPU cores, thrashing
# RAM/zram, and piling up behind Cargo's build-directory file lock.
#
#   ./tools/agent-cargo.sh build --profile agent --locked --bin rustudio
#   ./tools/agent-cargo.sh test -p rustudio-engine --lib my_filter
#
# Env overrides:
#   RUSTUDIO_AGENT_JOBS=6           # jobs per non-release slot (default: 6)
#   RUSTUDIO_AGENT_RELEASE_JOBS=10  # jobs for serialized --release build (default: 10)
#   RUSTUDIO_AGENT_SLOTS=2          # max concurrent non-release cargo builds (default: 2)
set -euo pipefail

if [ "$#" -eq 0 ]; then
    echo "Usage: $0 <cargo-subcommand> [args...]" >&2
    exit 2
fi

# Never allow agents to place multi-GB Cargo target dirs inside RAM-backed /tmp.
if [[ "${CARGO_TARGET_DIR:-}" == /tmp* ]]; then
    echo "Refusing CARGO_TARGET_DIR=${CARGO_TARGET_DIR}: /tmp is RAM-backed tmpfs. Use app/target or ~/.cache/rustudio-targets/." >&2
    exit 2
fi

LOCK_DIR="${XDG_RUNTIME_DIR:-/tmp}/rustudio-cargo-slots"
mkdir -p "$LOCK_DIR"

IS_RELEASE=0
HAS_EXPLICIT_JOBS=0
for arg in "$@"; do
    case "$arg" in
        --release|-r|--profile=release|--profile=release-web|--profile=release-android)
            IS_RELEASE=1
            ;;
        -j|-j*|--jobs|--jobs=*)
            HAS_EXPLICIT_JOBS=1
            ;;
    esac
done

run_cargo() {
    local default_jobs="$1"
    shift
    if [ "$HAS_EXPLICIT_JOBS" = 0 ] && [ -z "${CARGO_BUILD_JOBS:-}" ]; then
        export CARGO_BUILD_JOBS="$default_jobs"
    fi
    if command -v ionice >/dev/null 2>&1; then
        exec nice -n 15 ionice -c 3 cargo "$@"
    else
        exec nice -n 15 cargo "$@"
    fi
}

if [ "$IS_RELEASE" = 1 ]; then
    REL_JOBS="${RUSTUDIO_AGENT_RELEASE_JOBS:-10}"
    exec 9>"$LOCK_DIR/release.lock"
    flock 9
    run_cargo "$REL_JOBS" "$@"
fi

SLOTS="${RUSTUDIO_AGENT_SLOTS:-2}"
JOBS="${RUSTUDIO_AGENT_JOBS:-6}"

# Try to acquire a free slot without blocking; otherwise block on slot 0.
for (( i = 0; i < SLOTS; i++ )); do
    exec 9>"$LOCK_DIR/slot-${i}.lock"
    if flock -n 9; then
        run_cargo "$JOBS" "$@"
    fi
done

exec 9>"$LOCK_DIR/slot-0.lock"
flock 9
run_cargo "$JOBS" "$@"
