#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

usage() {
    cat <<'EOF'
usage: scripts/a30s-autonomous-probe.sh [options]

Drive a userless probe loop over an already-connected Galaxy A30s running TWRP.
For each iteration this script:
  1. reboots the device into Download mode and waits for Heimdall to see it
  2. flashes target/a30s/boot-probe.img to BOOT with scripts/a30s-flash.sh --yes
  3. waits for the probe image to boot, auto-reboot, and return to TWRP over adb
  4. pulls /sys/fs/pstore with scripts/a30s-read-log.sh and looks for the
     marker "probe: runtime_base=" in the newest log directory

Options:
  --serial SERIAL     adb serial (default: ${A30S_SERIAL:-first adb device})
  --iterations N      number of probe iterations (default: 1)
  --timeout SECONDS   timeout for each wait in seconds (default: 120)
  --restore           after the loop, reboot to Download mode and restore the
                      verified Gentoo BOOT backup with scripts/a30s-restore.sh
  --help              show this help and exit

This script never requests root and never invokes Heimdall to write a partition
directly. It only flashes BOOT through scripts/a30s-flash.sh and
scripts/a30s-restore.sh.
EOF
}

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
serial="${A30S_SERIAL:-}"
iterations="1"
timeout_seconds="120"
restore_after=false

while [[ $# -gt 0 ]]; do
    case "$1" in
        -h|--help)
            usage
            exit 0
            ;;
        --serial)
            if [[ $# -lt 2 ]]; then
                echo "error: --serial requires a value" >&2
                exit 2
            fi
            serial="$2"
            shift 2
            ;;
        --serial=*)
            serial="${1#*=}"
            shift
            ;;
        --iterations)
            if [[ $# -lt 2 ]]; then
                echo "error: --iterations requires a value" >&2
                exit 2
            fi
            iterations="$2"
            shift 2
            ;;
        --iterations=*)
            iterations="${1#*=}"
            shift
            ;;
        --timeout)
            if [[ $# -lt 2 ]]; then
                echo "error: --timeout requires a value" >&2
                exit 2
            fi
            timeout_seconds="$2"
            shift 2
            ;;
        --timeout=*)
            timeout_seconds="${1#*=}"
            shift
            ;;
        --restore)
            restore_after=true
            shift
            ;;
        --*)
            echo "error: unknown option '$1'" >&2
            exit 2
            ;;
        -*)
            echo "error: unknown option '$1'" >&2
            exit 2
            ;;
        *)
            echo "error: unexpected argument '$1'" >&2
            exit 2
            ;;
    esac
done

if [[ ! "$iterations" =~ ^[0-9]+$ || "$iterations" == "0" ]]; then
    echo "error: --iterations must be a positive integer" >&2
    exit 2
fi
if [[ ! "$timeout_seconds" =~ ^[0-9]+$ || "$timeout_seconds" == "0" ]]; then
    echo "error: --timeout must be a positive integer" >&2
    exit 2
fi

for tool in adb heimdall; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "error: $tool not found; install it and put it on PATH" >&2
        exit 1
    fi
done

flash_script="$repo_root/scripts/a30s-flash.sh"
read_log_script="$repo_root/scripts/a30s-read-log.sh"
restore_script="$repo_root/scripts/a30s-restore.sh"
probe_image="$repo_root/target/a30s/boot-probe.img"
pstore_root="$repo_root/target/a30s/pstore"

for script in "$flash_script" "$read_log_script" "$restore_script"; do
    if [[ ! -x "$script" ]]; then
        echo "error: required script not found or not executable: $script" >&2
        exit 1
    fi
done
if [[ ! -f "$probe_image" ]]; then
    echo "error: probe image not found: $probe_image" >&2
    echo "hint: fetch images with scripts/a30s-fetch-image.sh" >&2
    exit 1
fi

resolve_serial() {
    if [[ -n "$serial" ]]; then
        return 0
    fi
    local line device state _rest
    while IFS= read -r line; do
        line="${line%$'\r'}"
        [[ -z "$line" ]] && continue
        [[ "$line" == "List of devices attached" ]] && continue
        [[ "$line" == \** ]] && continue
        read -r device state _rest <<< "$line"
        if [[ "$state" == "recovery" || "$state" == "device" ]]; then
            serial="$device"
            return 0
        fi
    done < <(adb devices 2>/dev/null || true)
    return 1
}

adb_state() {
    adb -s "$serial" get-state 2>/dev/null || true
}

require_ready_device() {
    local state
    state="$(adb_state)"
    if [[ "$state" != "recovery" && "$state" != "device" ]]; then
        echo "error: no ready adb device for serial '$serial' (state: ${state:-none})" >&2
        adb devices -l >&2 || true
        echo "hint: boot TWRP and connect the phone over USB before running this script" >&2
        return 1
    fi
}

wait_for_download_mode() {
    local deadline=$((SECONDS + timeout_seconds))
    local output
    while (( SECONDS < deadline )); do
        if output="$(heimdall detect 2>&1)"; then
            if [[ "$output" != *"Failed to detect"* && "$output" != *"ERROR"* ]]; then
                return 0
            fi
        fi
        sleep 1
    done
    return 1
}

wait_for_recovery() {
    local deadline=$((SECONDS + timeout_seconds))
    local state
    while (( SECONDS < deadline )); do
        state="$(adb_state)"
        if [[ "$state" == "recovery" || "$state" == "device" ]]; then
            return 0
        fi
        sleep 1
    done
    return 1
}

restore_boot_backup() {
    echo "restoring verified Gentoo BOOT backup..."
    require_ready_device
    if ! adb -s "$serial" shell reboot download; then
        echo "error: failed to reboot device into Download mode for restore" >&2
        return 1
    fi
    if ! wait_for_download_mode; then
        echo "error: device did not enter Download mode within ${timeout_seconds}s for restore" >&2
        return 1
    fi
    "$restore_script" --yes
}

if ! resolve_serial; then
    echo "error: no adb device in recovery or device state found" >&2
    adb devices -l >&2 || true
    echo "hint: boot TWRP and connect the phone, or pass --serial SERIAL" >&2
    exit 1
fi
echo "using adb serial: $serial"

marker="probe: runtime_base="
found_dir=""
found_file=""
iteration=1

while (( iteration <= iterations )); do
    echo "iteration $iteration/$iterations: starting probe run"

    if ! require_ready_device; then
        exit 1
    fi

    echo "iteration $iteration/$iterations: rebooting to Download mode"
    if ! adb -s "$serial" shell reboot download; then
        echo "error: failed to reboot device into Download mode" >&2
        exit 1
    fi
    if ! wait_for_download_mode; then
        echo "error: device did not enter Download mode within ${timeout_seconds}s" >&2
        exit 1
    fi

    echo "iteration $iteration/$iterations: flashing probe image to BOOT"
    "$flash_script" "$probe_image" --yes

    echo "iteration $iteration/$iterations: waiting for probe boot and return to TWRP"
    if ! wait_for_recovery; then
        echo "error: device did not return to recovery within ${timeout_seconds}s" >&2
        exit 1
    fi

    echo "iteration $iteration/$iterations: pulling pstore logs"
    "$read_log_script" --serial "$serial" --output "$pstore_root"

    newest_dir="$(find "$pstore_root" -mindepth 1 -maxdepth 1 -type d -printf '%T@ %p\n' 2>/dev/null \
        | sort -n | tail -n 1 | cut -d' ' -f2-)"
    if [[ -z "$newest_dir" || ! -d "$newest_dir" ]]; then
        echo "error: no log output directory found under $pstore_root" >&2
        exit 1
    fi

    found_file=""
    if [[ -f "$newest_dir/pmsg-ramoops-0" ]] \
        && grep -qF -- "$marker" "$newest_dir/pmsg-ramoops-0"; then
        found_file="$newest_dir/pmsg-ramoops-0"
    else
        shopt -s nullglob
        for candidate in "$newest_dir"/*; do
            [[ -f "$candidate" ]] || continue
            [[ "$candidate" == "$newest_dir/manifest.txt" ]] && continue
            if grep -qF -- "$marker" "$candidate"; then
                found_file="$candidate"
                break
            fi
        done
        shopt -u nullglob
    fi

    if [[ -n "$found_file" ]]; then
        found_dir="$newest_dir"
        echo "marker found in: $found_file"
        grep -F -- "$marker" "$found_file" | head -n 5 || true
        echo "saved log directory: $found_dir"
        break
    fi

    echo "marker '$marker' not found in logs under $newest_dir" >&2
    iteration=$((iteration + 1))
done

if [[ "$restore_after" == true ]]; then
    restore_boot_backup
fi

if [[ -n "$found_file" ]]; then
    echo "probe marker found; saved path: $found_file"
    exit 0
fi
echo "error: marker '$marker' not found in any of $iterations probe iteration(s)" >&2
exit 1
