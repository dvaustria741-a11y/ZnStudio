#!/usr/bin/env bash
# Reap idle background compute hogs left behind by agent sessions:
#   - headless Android emulators (qemu-system-x86_64-headless) running >30 min
#   - GPU captures (*.rdc) in /tmp older than 60 min
#   - reports (never kills interactive windows) long-running headless rustudio runs
#
#   ./tools/reap-idle-compute.sh           # dry-run preview (default)
#   ./tools/reap-idle-compute.sh --apply   # stop idle emulators & clean /tmp .rdc captures
set -euo pipefail

APPLY=0
EMU_MIN="${RUSTUDIO_EMU_IDLE_MIN:-30}"
RDC_MIN="${RUSTUDIO_RDC_AGE_MIN:-60}"

while [ "$#" -gt 0 ]; do
    case "$1" in
        --apply) APPLY=1 ;;
        --dry-run) APPLY=0 ;;
        -h|--help)
            sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *) echo "unknown option: $1" >&2; exit 2 ;;
    esac
    shift
done

# 1. Check for idle headless QEMU Android emulators running longer than EMU_MIN minutes
while IFS= read -r line; do
    [ -n "$line" ] || continue
    pid=$(awk '{print $1}' <<<"$line")
    etimes=$(awk '{print $2}' <<<"$line")
    pcpu=$(awk '{print $3}' <<<"$line")
    rss_kb=$(awk '{print $4}' <<<"$line")
    mins=$(( etimes / 60 ))
    if [ "$mins" -ge "$EMU_MIN" ]; then
        echo "Idle headless emulator: PID=$pid uptime=${mins}m cpu=${pcpu}% rss=$((rss_kb/1024))MiB"
        if [ "$APPLY" = 1 ]; then
            if command -v adb >/dev/null 2>&1; then
                for serial in $(adb devices 2>/dev/null | awk '/^emulator-[0-9]+\t/{print $1}'); do
                    adb -s "$serial" emu kill >/dev/null 2>&1 || true
                done
            fi
            sleep 1
            kill -0 "$pid" 2>/dev/null && kill "$pid" 2>/dev/null || true
            echo "  -> stopped PID $pid"
        fi
    fi
done < <(ps -eo pid=,etimes=,pcpu=,rss=,args= | grep 'qemu-system-x86_64-headless' | grep -v grep || true)

# 2. Clean GPU captures in /tmp older than RDC_MIN minutes (RAM-backed tmpfs)
rdc_count=0
while IFS= read -r f; do
    [ -n "$f" ] || continue
    rdc_count=$((rdc_count + 1))
    sz=$(du -sh "$f" 2>/dev/null | awk '{print $1}')
    echo "Stale GPU capture: $f ($sz)"
    if [ "$APPLY" = 1 ]; then
        rm -f "$f"
    fi
done < <(find /tmp -maxdepth 4 -type f -name '*.rdc' -mmin "+$RDC_MIN" 2>/dev/null || true)
[ "$rdc_count" -gt 0 ] || echo "No stale GPU captures in /tmp (>${RDC_MIN}m)."

# 3. Report long-running headless rustudio runs (never touches interactive editor windows)
while IFS= read -r line; do
    [ -n "$line" ] || continue
    pid=$(awk '{print $1}' <<<"$line")
    etimes=$(awk '{print $2}' <<<"$line")
    pcpu=$(awk '{print $3}' <<<"$line")
    mins=$(( etimes / 60 ))
    if [ "$mins" -ge 30 ]; then
        echo "Long-running headless rustudio (report only): PID=$pid uptime=${mins}m cpu=${pcpu}%"
    fi
done < <(ps -eo pid=,etimes=,pcpu=,args= | grep -E 'rustudio.*--(play|bench|screenshot|self-test)' | grep -v grep || true)
