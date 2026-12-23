#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

usage() {
    cat <<'EOF'
usage: scripts/a30s-read-log.sh [options]

Pull /sys/fs/pstore from a Galaxy A30s over adb (TWRP or a running Linux
system). When no adb device or no pstore files are available, fall back to
capturing the debug UART output from a serial port when one is present. This
script only reads from the phone and never changes it or requests root.

Options:
  --serial SERIAL         adb serial (default: ${A30S_SERIAL:-first adb device})
  --output DIR            output directory (default: ${A30S_LOG_DIR})
  --serial-port DEVICE    serial port for fallback, for example /dev/ttyUSB0
                          (default: ${A30S_SERIAL_PORT:-a single ttyUSB/ttyACM})
  --baud RATE             serial baud rate (default: 115200)
  --capture-seconds N     serial capture duration in seconds (default: 10)
EOF
}

print_twrp_steps() {
    cat <<'EOF' >&2
Next steps:
  1. Power the phone off.
  2. Hold Volume Up + Power to boot into TWRP recovery.
  3. In TWRP, connect the USB cable to the PC.
  4. Confirm the device is listed with `adb devices` as `device` (accept the
     recovery ADB prompt if one appears). If several devices are listed, pass
     --serial SERIAL or set A30S_SERIAL.
  5. Run scripts/a30s-read-log.sh again.
For serial output, connect a USB-UART adapter to the A30s debug UART at
115200 8N1 and pass --serial-port /dev/ttyUSB0 (or set A30S_SERIAL_PORT).
EOF
}

repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
out_dir="${A30S_LOG_DIR:-$repo_root/target/a30s/pstore}"
serial="${A30S_SERIAL:-}"
serial_port="${A30S_SERIAL_PORT:-}"
baud="115200"
capture_seconds="10"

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
        --serial-port)
            if [[ $# -lt 2 ]]; then
                echo "error: --serial-port requires a device path" >&2
                exit 2
            fi
            serial_port="$2"
            shift 2
            ;;
        --serial-port=*)
            serial_port="${1#*=}"
            shift
            ;;
        --baud)
            if [[ $# -lt 2 ]]; then
                echo "error: --baud requires a value" >&2
                exit 2
            fi
            baud="$2"
            shift 2
            ;;
        --baud=*)
            baud="${1#*=}"
            shift
            ;;
        --capture-seconds)
            if [[ $# -lt 2 ]]; then
                echo "error: --capture-seconds requires a value" >&2
                exit 2
            fi
            capture_seconds="$2"
            shift 2
            ;;
        --capture-seconds=*)
            capture_seconds="${1#*=}"
            shift
            ;;
        --output)
            if [[ $# -lt 2 ]]; then
                echo "error: --output requires a path" >&2
                exit 2
            fi
            out_dir="$2"
            shift 2
            ;;
        --output=*)
            out_dir="${1#*=}"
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

if [[ ! "$baud" =~ ^[0-9]+$ ]]; then
    echo "error: --baud must be a positive integer" >&2
    exit 2
fi
if [[ ! "$capture_seconds" =~ ^[0-9]+$ || "$capture_seconds" == "0" ]]; then
    echo "error: --capture-seconds must be a positive integer" >&2
    exit 2
fi

find_serial_port() {
    if [[ -n "$serial_port" ]]; then
        if [[ -e "$serial_port" ]]; then
            echo "$serial_port"
            return 0
        fi
        echo "error: serial port not found: $serial_port" >&2
        return 1
    fi
    shopt -s nullglob
    local ports=(/dev/ttyUSB* /dev/ttyACM*)
    shopt -u nullglob
    if [[ ${#ports[@]} -eq 0 ]]; then
        return 1
    fi
    if [[ ${#ports[@]} -gt 1 ]]; then
        echo "warning: multiple serial ports found (${ports[*]}); pass --serial-port DEVICE" >&2
        return 1
    fi
    echo "${ports[0]}"
}

serial_used_port=""
capture_serial() {
    local port="$1"
    local log_file="$dest/serial.log"
    if [[ ! -r "$port" ]]; then
        echo "warning: serial port $port is not readable (check device permissions; do not run as root)" >&2
        return 1
    fi
    if ! command -v stty >/dev/null 2>&1; then
        echo "warning: stty not found; cannot configure serial port $port" >&2
        return 1
    fi
    if ! command -v timeout >/dev/null 2>&1; then
        echo "warning: timeout not found; cannot bound serial capture" >&2
        return 1
    fi
    if ! stty -F "$port" "$baud" raw -echo 2>/dev/null; then
        echo "warning: failed to configure serial port $port at $baud baud" >&2
        return 1
    fi
    echo "capturing serial output from $port at $baud baud for ${capture_seconds}s..."
    timeout "$capture_seconds" cat "$port" > "$log_file" 2>/dev/null || true
    if [[ ! -s "$log_file" ]]; then
        echo "warning: no serial bytes captured from $port" >&2
        return 1
    fi
    serial_used_port="$port"
    return 0
}

stamp="$(date -u +%Y%m%dT%H%M%SZ)"
dest="$out_dir/$stamp"
mkdir -p "$dest"

adb_ready=false
adb_cmd=(adb)
if [[ -n "$serial" ]]; then
    adb_cmd+=(-s "$serial")
fi

if command -v adb >/dev/null 2>&1; then
    state="$("${adb_cmd[@]}" get-state 2>/dev/null || true)"
    if [[ "$state" == "device" || "$state" == "recovery" ]]; then
        adb_ready=true
    else
        echo "note: no ready adb device (state: ${state:-none})" >&2
        adb devices -l >&2 || true
    fi
else
    echo "note: adb not found; trying serial capture if available" >&2
fi

files=()
if "$adb_ready"; then
    listing="$("${adb_cmd[@]}" shell 'ls -1 /sys/fs/pstore 2>/dev/null' </dev/null || true)"
    while IFS= read -r name; do
        name="${name%$'\r'}"
        if [[ -z "$name" ]]; then
            continue
        fi
        case "$name" in
            .|..|*/*)
                continue
                ;;
        esac
        if "${adb_cmd[@]}" pull "/sys/fs/pstore/$name" "$dest/$name" >/dev/null; then
            files+=("$name")
        else
            echo "warning: failed to pull /sys/fs/pstore/$name" >&2
        fi
    done <<< "$listing"
fi

serial_captured=false
if [[ ${#files[@]} -eq 0 ]]; then
    candidate=""
    if candidate="$(find_serial_port)"; then
        if capture_serial "$candidate"; then
            serial_captured=true
        fi
    fi
fi

{
    printf 'timestamp_utc=%s\n' "$stamp"
    printf 'serial=%s\n' "${serial:-first-adb-device}"
    printf 'destination=%s\n' "$dest"
    if [[ ${#files[@]} -gt 0 ]]; then
        for name in "${files[@]}"; do
            printf 'file=%s\n' "$name"
        done
    fi
    if "$serial_captured"; then
        printf 'serial_port=%s\n' "$serial_used_port"
        printf 'baud=%s\n' "$baud"
        printf 'capture_seconds=%s\n' "$capture_seconds"
        printf 'file=serial.log\n'
    fi
} > "$dest/manifest.txt"

if [[ ${#files[@]} -eq 0 && "$serial_captured" == false ]]; then
    echo "error: no pstore files from adb and no serial capture available" >&2
    echo "saved manifest only: $dest/manifest.txt" >&2
    echo "hint: boot TWRP or SpellX so ramoops records exist, or connect the debug UART" >&2
    print_twrp_steps
    exit 1
fi

if [[ ${#files[@]} -gt 0 ]]; then
    echo "saved ${#files[@]} pstore file(s) to $dest"
    for name in "${files[@]}"; do
        echo "  $name"
    done
fi
if "$serial_captured"; then
    serial_bytes="$(wc -c < "$dest/serial.log" | tr -d ' ')"
    echo "saved serial capture from $serial_used_port to $dest/serial.log ($serial_bytes bytes)"
fi
echo "manifest: $dest/manifest.txt"
if [[ ${#files[@]} -gt 0 ]]; then
    echo "next: read console-ramoops-0, dmesg-ramoops-0 and pmsg-ramoops-0 for the last boot output and fault records"
else
    echo "next: read $dest/serial.log for the captured debug UART boot output"
fi
