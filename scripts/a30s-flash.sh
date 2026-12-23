#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

usage() {
    cat <<'EOF'
usage: scripts/a30s-flash.sh <boot.img> [options]

Verify a boot image and its CI marker, then flash ONLY the BOOT partition over
Heimdall after an interactive confirmation.

Before flashing, this script requires:
  - a CI marker at <boot.img>.ci with status=passed matching the image SHA-256
  - a saved original BOOT backup with a matching SHA-256 file
  - a boot image that passes bootimg check --require-kernel-header
  - a device detected by heimdall

Options:
  --ci-marker PATH     CI marker path (default: <boot.img>.ci)
  --backup PATH        saved original BOOT image (default: ${A30S_BACKUP_IMAGE})
  --sha256-file PATH   backup SHA-256 file (default: <backup>.sha256)
  --check              verify everything and heimdall detect, then stop
  --yes                skip the interactive confirmation prompt

This script only ever runs `heimdall flash --BOOT <boot.img>`. It never flashes
any other partition and never requests root. Press Ctrl-C to abort at any point.
EOF
}

print_download_mode() {
    cat <<'EOF' >&2
Enter Download mode on the Galaxy A30s:
  1. Power the phone off.
  2. Hold Volume Down + Power until the warning screen appears.
  3. Press Volume Up to confirm and enter Download mode.
  4. Connect the USB cable to the PC.
EOF
}

print_next_steps() {
    cat <<'EOF'
Next steps:
  1. Disconnect the USB cable.
  2. Hold Power + Volume Down for about 7 seconds to leave Download mode.
  3. Let the phone boot. If it does not boot, boot TWRP recovery
     (power off, then hold Volume Up + Power) and run scripts/a30s-read-log.sh.
  4. To flash the saved original boot image back to BOOT:
     scripts/a30s-restore.sh
EOF
}

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
image=""
marker=""
backup="${A30S_BACKUP_IMAGE:-$repo_root/target/a30s/original-boot.img}"
hash_file="${A30S_BACKUP_SHA256:-}"
check_only=false
assume_yes=false

while [[ $# -gt 0 ]]; do
    case "$1" in
        -h|--help)
            usage
            exit 0
            ;;
        --ci-marker)
            if [[ $# -lt 2 ]]; then
                echo "error: --ci-marker requires a path" >&2
                exit 2
            fi
            marker="$2"
            shift 2
            ;;
        --ci-marker=*)
            marker="${1#*=}"
            shift
            ;;
        --backup)
            if [[ $# -lt 2 ]]; then
                echo "error: --backup requires a path" >&2
                exit 2
            fi
            backup="$2"
            shift 2
            ;;
        --backup=*)
            backup="${1#*=}"
            shift
            ;;
        --sha256-file)
            if [[ $# -lt 2 ]]; then
                echo "error: --sha256-file requires a path" >&2
                exit 2
            fi
            hash_file="$2"
            shift 2
            ;;
        --sha256-file=*)
            hash_file="${1#*=}"
            shift
            ;;
        --check)
            check_only=true
            shift
            ;;
        --yes)
            assume_yes=true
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
            if [[ -n "$image" ]]; then
                echo "error: unexpected extra argument '$1'" >&2
                exit 2
            fi
            image="$1"
            shift
            ;;
    esac
done

if [[ -z "$image" ]]; then
    usage >&2
    exit 2
fi

if [[ -z "$hash_file" ]]; then
    hash_file="${backup}.sha256"
fi

if [[ ! -f "$image" ]]; then
    echo "error: boot image not found: $image" >&2
    exit 1
fi

marker="${marker:-${image}.ci}"

if [[ ! -f "$marker" ]]; then
    echo "error: refusing to flash: CI marker not found at $marker" >&2
    echo "hint: only CI should create the marker after checks pass: bootimg ci-mark --image <boot.img> --marker <marker> --commit <sha> --run-id <id>" >&2
    exit 1
fi

if [[ ! -f "$backup" ]]; then
    echo "error: refusing to flash: saved original BOOT backup not found at $backup" >&2
    echo "hint: back up the BOOT partition and record it with:" >&2
    echo "      scripts/a30s-restore.sh --save-backup <original-boot.img>" >&2
    echo "hint: or pass --backup PATH / set A30S_BACKUP_IMAGE" >&2
    exit 1
fi

if [[ ! -f "$hash_file" ]]; then
    echo "error: refusing to flash: backup SHA-256 file not found at $hash_file" >&2
    echo "hint: record it with: scripts/a30s-restore.sh --save-backup <original-boot.img>" >&2
    exit 1
fi

expected=""
IFS=$' \t' read -r expected _rest < "$hash_file" || true
expected="${expected//$'\r'/}"
if [[ ! "$expected" =~ ^[0-9a-fA-F]{64}$ ]]; then
    echo "error: refusing to flash: $hash_file does not start with a SHA-256 digest" >&2
    exit 1
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "error: cargo not found; install the pinned Rust toolchain" >&2
    exit 1
fi

cargo build --quiet --manifest-path "$repo_root/Cargo.toml" --package bootimg
tool="${CARGO_TARGET_DIR:-$repo_root/target}/debug/bootimg"
if [[ ! -x "$tool" ]]; then
    echo "error: bootimg tool not found at $tool after cargo build" >&2
    exit 1
fi

backup_actual="$("$tool" hash "$backup")"
if [[ "${expected,,}" != "${backup_actual,,}" ]]; then
    echo "error: refusing to flash: saved backup SHA-256 mismatch for $backup" >&2
    echo "expected: ${expected,,}" >&2
    echo "actual:   ${backup_actual,,}" >&2
    exit 1
fi
if ! "$tool" check "$backup" >/dev/null; then
    echo "error: refusing to flash: saved backup $backup is not a valid boot image" >&2
    exit 1
fi
echo "backup SHA-256 verified: $backup"

echo "boot image:"
"$tool" inspect "$image"

if ! "$tool" check --require-kernel-header "$image"; then
    echo "error: refusing to flash: boot image failed validation" >&2
    exit 1
fi

echo "verifying CI marker: $marker"
if ! "$tool" ci-verify --image "$image" --marker "$marker"; then
    echo "error: refusing to flash: CI marker verification failed" >&2
    exit 1
fi

if ! command -v heimdall >/dev/null 2>&1; then
    echo "error: heimdall not found; install heimdall (for example the heimdall-flash package)" >&2
    exit 1
fi

echo "checking for a device in Download mode..."
if ! detect_output="$(heimdall detect 2>&1)"; then
    echo "error: heimdall detect did not find a device in Download mode" >&2
    if [[ -n "$detect_output" ]]; then
        echo "$detect_output" >&2
    fi
    print_download_mode
    exit 1
fi
if [[ "$detect_output" == *"Failed to detect"* || "$detect_output" == *"ERROR"* ]]; then
    echo "error: heimdall detect did not find a device in Download mode" >&2
    echo "$detect_output" >&2
    print_download_mode
    exit 1
fi
if [[ -n "$detect_output" ]]; then
    echo "$detect_output"
fi
echo "device detected by heimdall"

if "$check_only"; then
    echo "checks passed; not flashing (--check)"
    exit 0
fi

if [[ "$assume_yes" == false ]]; then
    echo "About to flash ONLY the BOOT partition with: $image"
    echo "The saved original backup is verified at: $backup"
    printf 'Type "flash" to confirm: '
    IFS= read -r reply || reply=""
    if [[ "$reply" != "flash" ]]; then
        echo "aborted: not flashing" >&2
        exit 1
    fi
fi

echo "flashing BOOT only: heimdall flash --BOOT $image"
heimdall flash --BOOT "$image"

print_next_steps
