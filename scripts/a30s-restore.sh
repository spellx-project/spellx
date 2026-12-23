#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

usage() {
    cat <<'EOF'
usage: scripts/a30s-restore.sh [--check] [--yes]
       scripts/a30s-restore.sh --save-backup <original-boot.img> [--backup PATH]

Restore the saved original boot image to the BOOT partition only over Heimdall.

Normal restore refuses to run unless both the saved original boot image and its
SHA-256 file exist and match. It also requires the image to parse as a boot
image. It only ever runs `heimdall flash --BOOT <saved-image>` after an
interactive confirmation. Use --yes to skip the prompt, and --check to verify
the backup and device detection without flashing.

--save-backup copies an already backed-up original boot image to the backup path
and records its SHA-256, without touching the phone.

Defaults:
  backup     ${A30S_BACKUP_IMAGE:-target/a30s/original-boot.img}
  hash file  ${A30S_BACKUP_SHA256:-<backup>.sha256}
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
  3. Let the phone boot the restored working Linux/uniLoader image (not stock
     Android).
EOF
}

repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
backup="${A30S_BACKUP_IMAGE:-$repo_root/target/a30s/original-boot.img}"
hash_file="${A30S_BACKUP_SHA256:-}"
check_only=false
assume_yes=false
save_backup=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        -h|--help)
            usage
            exit 0
            ;;
        --check)
            check_only=true
            shift
            ;;
        --yes)
            assume_yes=true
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
        --save-backup)
            if [[ $# -lt 2 ]]; then
                echo "error: --save-backup requires a path" >&2
                exit 2
            fi
            save_backup="$2"
            shift 2
            ;;
        --save-backup=*)
            save_backup="${1#*=}"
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

if [[ -z "$hash_file" ]]; then
    hash_file="${backup}.sha256"
fi

if ! command -v cargo >/dev/null 2>&1; then
    echo "error: cargo not found; install the pinned Rust toolchain" >&2
    exit 1
fi

cargo --config "$repo_root/.cargo/config.toml" build --quiet --manifest-path "$repo_root/Cargo.toml" --package bootimg
tool="${CARGO_TARGET_DIR:-$repo_root/target}/debug/bootimg"
if [[ ! -x "$tool" ]]; then
    echo "error: bootimg tool not found at $tool after cargo build" >&2
    exit 1
fi

if [[ -n "$save_backup" ]]; then
    if [[ ! -f "$save_backup" ]]; then
        echo "error: original boot image not found: $save_backup" >&2
        exit 1
    fi
    if ! "$tool" inspect "$save_backup" >/dev/null; then
        echo "error: refusing to save: $save_backup is not a valid boot image" >&2
        exit 1
    fi
    mkdir -p "$(dirname "$backup")"
    cp -- "$save_backup" "$backup"
    actual="$("$tool" hash "$backup")"
    printf '%s  %s\n' "$actual" "$(basename "$backup")" > "$hash_file"
    echo "saved original boot image: $backup"
    echo "saved SHA-256 file: $hash_file"
    echo "sha256: $actual"
    echo "restore later with: scripts/a30s-restore.sh"
    exit 0
fi

if [[ ! -f "$backup" ]]; then
    echo "error: refusing to restore: saved original boot image not found at $backup" >&2
    echo "hint: after backing up the original BOOT partition, run: scripts/a30s-restore.sh --save-backup <original-boot.img>" >&2
    echo "hint: or set A30S_BACKUP_IMAGE / pass --backup PATH" >&2
    exit 1
fi

if [[ ! -f "$hash_file" ]]; then
    echo "error: refusing to restore: SHA-256 file not found at $hash_file" >&2
    echo "hint: record the original image hash with: scripts/a30s-restore.sh --save-backup <original-boot.img>" >&2
    echo "hint: or create the file with: bootimg hash <backup> > <backup>.sha256" >&2
    exit 1
fi

expected=""
IFS=$' \t' read -r expected _rest < "$hash_file" || true
expected="${expected//$'\r'/}"
if [[ ! "$expected" =~ ^[0-9a-fA-F]{64}$ ]]; then
    echo "error: refusing to restore: $hash_file does not start with a SHA-256 digest" >&2
    exit 1
fi

actual="$("$tool" hash "$backup")"
expected_lc="${expected,,}"
actual_lc="${actual,,}"
if [[ "$expected_lc" != "$actual_lc" ]]; then
    echo "error: refusing to restore: SHA-256 mismatch for $backup" >&2
    echo "expected: $expected_lc" >&2
    echo "actual:   $actual_lc" >&2
    exit 1
fi
echo "backup SHA-256 verified"

echo "boot image:"
if ! "$tool" inspect "$backup"; then
    echo "error: refusing to restore: saved file is not a valid boot image" >&2
    exit 1
fi
if ! "$tool" check "$backup"; then
    echo "error: refusing to restore: saved file failed boot image validation" >&2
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
    echo "About to restore ONLY the BOOT partition from: $backup"
    printf 'Type "restore" to confirm: '
    IFS= read -r reply || reply=""
    if [[ "$reply" != "restore" ]]; then
        echo "aborted: not flashing" >&2
        exit 1
    fi
fi

echo "flashing saved original BOOT only: heimdall flash --BOOT $backup"
heimdall flash --BOOT "$backup"

print_next_steps
