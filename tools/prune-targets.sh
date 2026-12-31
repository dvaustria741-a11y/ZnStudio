#!/usr/bin/env bash
# Safely prune stale Cargo incremental caches, old debug deps, and idle worktree target dirs.
#
#   tools/prune-targets.sh                  # dry-run (default safe preview)
#   tools/prune-targets.sh --apply          # prune app/target caches >1 day old
#   tools/prune-targets.sh --apply --days 3 # custom age threshold in days
#   tools/prune-targets.sh --apply --worktrees
#                                           # also delete target/ caches in clean idle wt-* worktrees
set -euo pipefail

APP_DIR="$(cd "$(dirname "$0")/.." && pwd)"
ROOT_DIR="$(cd "$APP_DIR/.." && pwd)"

APPLY=0
DAYS=1
INCLUDE_WORKTREES=0

while [ "$#" -gt 0 ]; do
    case "$1" in
        --apply) APPLY=1 ;;
        --dry-run) APPLY=0 ;;
        --days)
            shift
            DAYS="${1:?--days requires an integer}"
            ;;
        --worktrees) INCLUDE_WORKTREES=1 ;;
        -h|--help)
            sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "unknown option: $1" >&2
            exit 2
            ;;
    esac
    shift
done

if [ "$APPLY" = 1 ] && pgrep -x cargo >/dev/null 2>&1; then
    echo "Refusing to prune while a cargo process is running; retry once builds finish." >&2
    exit 1
fi

python3 - "$APP_DIR" "$ROOT_DIR" "$DAYS" "$APPLY" "$INCLUDE_WORKTREES" <<'PY'
import os, sys, time, shutil, subprocess

app_dir, root_dir, days_s, apply_s, inc_wt_s = sys.argv[1:6]
cutoff = time.time() - float(days_s) * 86400.0
apply = apply_s == "1"
inc_wt = inc_wt_s == "1"

def dir_size_and_mtime(path):
    total = 0
    newest = 0.0
    for r, ds, fs in os.walk(path):
        for f in fs:
            p = os.path.join(r, f)
            try:
                st = os.lstat(p)
                total += st.st_size
                if st.st_mtime > newest:
                    newest = st.st_mtime
            except OSError:
                pass
    return total, newest

reclaimed = 0

# 1. Prune stale incremental session directories under app/target/*/incremental
target_dir = os.path.join(app_dir, "target")
if os.path.isdir(target_dir):
    for prof in os.listdir(target_dir):
        inc = os.path.join(target_dir, prof, "incremental")
        if not os.path.isdir(inc):
            continue
        for entry in os.scandir(inc):
            if not entry.is_dir():
                continue
            sz, newest = dir_size_and_mtime(entry.path)
            if newest < cutoff:
                reclaimed += sz
                if apply:
                    shutil.rmtree(entry.path, ignore_errors=True)

        # Prune stale hashed files in debug/deps (keep active <days old artifacts)
        if prof == "debug":
            deps = os.path.join(target_dir, prof, "deps")
            if os.path.isdir(deps):
                for entry in os.scandir(deps):
                    try:
                        st = entry.stat(follow_symlinks=False)
                        if st.st_mtime < cutoff:
                            reclaimed += st.st_size
                            if apply:
                                if entry.is_dir(follow_symlinks=False):
                                    shutil.rmtree(entry.path, ignore_errors=True)
                                else:
                                    os.unlink(entry.path)
                    except OSError:
                        pass

# 2. Optionally prune build target dirs inside clean, idle sibling wt-* worktrees
if inc_wt and os.path.isdir(root_dir):
    for name in sorted(os.listdir(root_dir)):
        if not name.startswith("wt-"):
            continue
        wt_root = os.path.join(root_dir, name)
        if not os.path.isdir(wt_root):
            continue
        wt_app = os.path.join(wt_root, "app")
        # Never touch dirty worktrees
        if os.path.isdir(wt_app):
            res = subprocess.run(["git", "-C", wt_app, "status", "--porcelain"], capture_output=True, text=True)
            if res.returncode != 0 or res.stdout.strip():
                continue
        for cand in (
            os.path.join(wt_app, "target"),
            os.path.join(wt_root, "target"),
            os.path.join(wt_root, "checks-target"),
            os.path.join(wt_root, "fx-target"),
        ):
            if not os.path.isdir(cand):
                continue
            sz, newest = dir_size_and_mtime(cand)
            if newest < cutoff:
                print(f"  {'DELETE' if apply else 'WOULD DELETE'} {cand} ({sz/1e9:.2f} GB)")
                reclaimed += sz
                if apply:
                    shutil.rmtree(cand, ignore_errors=True)

mode = "Reclaimed" if apply else "Would reclaim"
print(f"{mode} {reclaimed/1e9:.2f} GB (threshold > {days_s}d)")
PY
