#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

usage() {
    cat <<'EOF'
usage: scripts/a30s-restore.sh [--check] [--yes] [--twrp] [--serial SERIAL]
       scripts/a30s-restore.sh --save-backup <original-boot.img> [--backup PATH]

Restore the saved original boot image to the BOOT partition.

Normal restore refuses to run unless both the saved original boot image and its
SHA-256 file exist and match. It also requires the image to parse as a boot
image. In Download mode it only ever runs `heimdall flash --BOOT <saved-image>`
after an interactive confirmation. With --twrp it verifies the same backup,
pushes it to a TWRP adb device, verifies the on-device SHA-256, writes only the
BOOT block device with dd, syncs, and reboots straight back into TWRP without
booting the restored image. Use --yes to skip the prompt, and --check to verify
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

print_twrp_steps() {
    cat <<'EOF' >&2
The TWRP restore path needs a phone already running TWRP recovery with adb
access and the TWRP adb shell uid 0. If the phone is not in TWRP:
  1. Power the phone off.
  2. Hold Volume Up + Power until TWRP starts.
  3. Connect the USB cable and accept the recovery ADB prompt if one appears.
  4. Run this restore command again.
EOF
}

repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
backup="${A30S_BACKUP_IMAGE:-$repo_root/target/a30s/original-boot.img}"
hash_file="${A30S_BACKUP_SHA256:-}"
check_only=false
assume_yes=false
save_backup=""
twrp_mode=false
serial="${A30S_SERIAL:-}"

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
        --twrp)
            twrp_mode=true
            shift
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

if [[ "$twrp_mode" == true ]]; then
    if ! command -v adb >/dev/null 2>&1; then
        echo "error: adb not found; install adb to use the TWRP restore path" >&2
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
    if ! resolve_serial; then
        echo "error: no adb device in TWRP recovery state found" >&2
        adb devices -l >&2 || true
        print_twrp_steps
        exit 1
    fi
    state="$(adb -s "$serial" get-state 2>/dev/null || true)"
    if [[ "$state" != "recovery" && "$state" != "device" ]]; then
        echo "error: adb device '$serial' is not ready (state: ${state:-none})" >&2
        print_twrp_steps
        exit 1
    fi
    twrp_version="$(adb -s "$serial" shell getprop ro.twrp.version </dev/null 2>/dev/null | tr -d '\r\n')"
    if [[ -z "$twrp_version" ]]; then
        echo "error: adb device '$serial' is not running TWRP recovery" >&2
        print_twrp_steps
        exit 1
    fi
    shell_uid="$(adb -s "$serial" shell id -u </dev/null 2>/dev/null | tr -d '\r\n')"
    if [[ "$shell_uid" != "0" ]]; then
        echo "error: TWRP adb shell uid is '${shell_uid:-unknown}', expected 0; refusing to write BOOT" >&2
        print_twrp_steps
        exit 1
    fi
    if ! adb -s "$serial" shell 'test -b /dev/block/by-name/boot' </dev/null >/dev/null 2>&1; then
        echo "error: TWRP did not expose the BOOT block device at /dev/block/by-name/boot" >&2
        exit 1
    fi
    echo "backup SHA-256 verified on host; device $serial runs TWRP $twrp_version"
    if "$check_only"; then
        echo "checks passed; not flashing (--check)"
        exit 0
    fi
    if [[ "$assume_yes" == false ]]; then
        echo "About to write ONLY the BOOT block device from: $backup"
        echo "The backup SHA-256 is verified before the write and the phone reboots to TWRP, not the restored image."
        printf 'Type "restore" to confirm: '
        IFS= read -r reply || reply=""
        if [[ "$reply" != "restore" ]]; then
            echo "aborted: not flashing" >&2
            exit 1
        fi
    fi
    remote_image="/tmp/spellx-original-boot.img"
    echo "pushing verified backup to TWRP: $remote_image"
    if ! adb -s "$serial" push "$backup" "$remote_image" >/dev/null; then
        echo "error: failed to push backup to TWRP" >&2
        exit 1
    fi
    device_hash="$(adb -s "$serial" shell sha256sum "$remote_image" </dev/null 2>/dev/null | tr -d '\r' | awk 'NR == 1 { print $1 }')"
    device_hash_lc="${device_hash,,}"
    if [[ "$device_hash_lc" != "$expected_lc" ]]; then
        echo "error: refusing to write BOOT: on-device backup SHA-256 mismatch" >&2
        echo "expected: $expected_lc" >&2
        echo "actual:   $device_hash_lc" >&2
        adb -s "$serial" shell "rm -f $remote_image" </dev/null >/dev/null 2>&1 || true
        exit 1
    fi
    echo "on-device backup SHA-256 verified"
    if ! adb -s "$serial" shell "dd if=$remote_image of=/dev/block/by-name/boot bs=4096" </dev/null; then
        echo "error: writing BOOT through TWRP dd failed" >&2
        exit 1
    fi
    if ! adb -s "$serial" shell 'sync' </dev/null; then
        echo "error: sync after BOOT restore failed" >&2
        exit 1
    fi
    adb -s "$serial" shell "rm -f $remote_image" </dev/null >/dev/null 2>&1 || true
    if ! adb -s "$serial" reboot recovery >/dev/null 2>&1; then
        echo "error: failed to request reboot to TWRP after restore; do not boot the restored image" >&2
        print_twrp_steps
        exit 1
    fi
    deadline=$((SECONDS + 120))
    returned=false
    while (( SECONDS < deadline )); do
        state="$(adb -s "$serial" get-state 2>/dev/null || true)"
        if [[ "$state" == "recovery" || "$state" == "device" ]]; then
            version="$(adb -s "$serial" shell getprop ro.twrp.version </dev/null 2>/dev/null | tr -d '\r\n')"
            if [[ -n "$version" ]]; then
                returned=true
                break
            fi
        fi
        sleep 1
    done
    if [[ "$returned" != true ]]; then
        echo "error: phone did not return to TWRP within 120s after restore" >&2
        print_twrp_steps
        exit 1
    fi
    echo "restore complete: verified original BOOT flashed through TWRP; phone is in TWRP"
    exit 0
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
