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
  - a SHA-256 sidecar at <boot.img>.sha256 matching the image
  - a provenance sidecar at <boot.img>.fetched written by
    scripts/a30s-fetch-image.sh for the checked-out commit
  - marker commit and run_id matching the fetched provenance and the marker
    commit equal to the current git HEAD commit
  - a saved original BOOT backup with a matching SHA-256 file
  - a boot image that passes bootimg check --require-kernel-header
  - a device detected by heimdall

Options:
  --ci-marker PATH     CI marker path (default: <boot.img>.ci)
  --image-sha256 PATH  image SHA-256 sidecar (default: <boot.img>.sha256)
  --fetched PATH       fetch provenance sidecar (default: <boot.img>.fetched)
  --backup PATH        saved original BOOT image (default: ${A30S_BACKUP_IMAGE})
  --sha256-file PATH   backup SHA-256 file (default: <backup>.sha256)
  --check              verify everything and heimdall detect, then stop
  --yes                skip the interactive confirmation prompt

This script only ever runs `heimdall flash --BOOT <boot.img>`. It never flashes
any other partition and never requests root. Press Ctrl-C to abort at any point.

Fetch and verify images published by a successful main CI run with:
  scripts/a30s-fetch-image.sh
EOF
}

print_download_mode() {
    cat <<'EOF' >&2
Enter Download mode on the Galaxy A30s:
  1. Power the phone off.
  2. Hold Volume Up + Volume Down and connect the USB cable to the PC.
  3. Release the keys when the warning screen appears.
  4. Press Volume Up to confirm and enter Download mode.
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

repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
image=""
marker=""
image_sha_file=""
fetched=""
backup="${A30S_BACKUP_IMAGE:-$repo_root/target/a30s/original-boot.img}"
hash_file="${A30S_BACKUP_SHA256:-}"
check_only=false
assume_yes=false

field_value() {
    local file="$1"
    local key="$2"
    local skip_first="$3"
    local line k v value="" count=0 first=true
    while IFS= read -r line || [[ -n "$line" ]]; do
        line="${line%$'\r'}"
        if [[ "$skip_first" == true && "$first" == true ]]; then
            first=false
            continue
        fi
        first=false
        [[ -z "$line" ]] && continue
        [[ "$line" == *=* ]] || return 1
        k="${line%%=*}"
        v="${line#*=}"
        if [[ "$k" == "$key" ]]; then
            count=$((count + 1))
            value="$v"
        fi
    done < "$file"
    [[ "$count" -eq 1 ]] || return 1
    printf '%s' "$value"
}

validate_fetched_keys() {
    local file="$1"
    local line key
    while IFS= read -r line || [[ -n "$line" ]]; do
        line="${line%$'\r'}"
        [[ -z "$line" ]] && continue
        if [[ "$line" != *=* ]]; then
            echo "error: refusing to flash: malformed provenance line '$line' in $file" >&2
            return 1
        fi
        key="${line%%=*}"
        case "$key" in
            source|artifact|commit|run_id|image_sha256) ;;
            *)
                echo "error: refusing to flash: unknown provenance field '$key' in $file" >&2
                return 1
                ;;
        esac
        if [[ -z "${line#*=}" ]]; then
            echo "error: refusing to flash: empty provenance field '$key' in $file" >&2
            return 1
        fi
    done < "$file"
    return 0
}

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
        --image-sha256)
            if [[ $# -lt 2 ]]; then
                echo "error: --image-sha256 requires a path" >&2
                exit 2
            fi
            image_sha_file="$2"
            shift 2
            ;;
        --image-sha256=*)
            image_sha_file="${1#*=}"
            shift
            ;;
        --fetched)
            if [[ $# -lt 2 ]]; then
                echo "error: --fetched requires a path" >&2
                exit 2
            fi
            fetched="$2"
            shift 2
            ;;
        --fetched=*)
            fetched="${1#*=}"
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
image_sha_file="${image_sha_file:-${image}.sha256}"
fetched="${fetched:-${image}.fetched}"

if [[ ! -f "$marker" ]]; then
    echo "error: refusing to flash: CI marker not found at $marker" >&2
    echo "hint: fetch images marked by a successful main CI run with scripts/a30s-fetch-image.sh" >&2
    echo "hint: only CI should create the marker after checks pass: bootimg ci-mark --image <boot.img> --marker <marker> --commit <sha> --run-id <id>" >&2
    exit 1
fi

if [[ ! -f "$image_sha_file" ]]; then
    echo "error: refusing to flash: image SHA-256 sidecar not found at $image_sha_file" >&2
    echo "hint: fetch images with scripts/a30s-fetch-image.sh (writes <image>.sha256)" >&2
    exit 1
fi

if [[ ! -f "$fetched" ]]; then
    echo "error: refusing to flash: fetch provenance not found at $fetched" >&2
    echo "hint: fetch images with scripts/a30s-fetch-image.sh (writes <image>.fetched)" >&2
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

image_expected=""
image_sidecar_name=""
image_extra=""
IFS=$' \t' read -r image_expected image_sidecar_name image_extra < "$image_sha_file" || true
image_expected="${image_expected//$'\r'/}"
image_sidecar_name="${image_sidecar_name//$'\r'/}"
if [[ ! "$image_expected" =~ ^[0-9a-fA-F]{64}$ ]]; then
    echo "error: refusing to flash: $image_sha_file does not start with a SHA-256 digest" >&2
    exit 1
fi
if [[ "$image_sidecar_name" != "$(basename "$image")" || -n "${image_extra:-}" ]]; then
    echo "error: refusing to flash: $image_sha_file must have the form '<sha256>  $(basename "$image")'" >&2
    exit 1
fi

if ! command -v git >/dev/null 2>&1; then
    echo "error: git not found; the checked-out commit is required before flashing" >&2
    exit 1
fi
if ! current_head="$(git -C "$repo_root" rev-parse HEAD 2>/dev/null)"; then
    echo "error: refusing to flash: could not resolve the current git HEAD commit" >&2
    exit 1
fi
current_head="${current_head,,}"
if [[ ! "$current_head" =~ ^[0-9a-f]{7,64}$ ]]; then
    echo "error: refusing to flash: current git HEAD '$current_head' is not a commit digest" >&2
    exit 1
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

image_actual="$("$tool" hash "$image")"
if [[ "${image_expected,,}" != "${image_actual,,}" ]]; then
    echo "error: refusing to flash: image SHA-256 sidecar mismatch for $image" >&2
    echo "expected: ${image_expected,,}" >&2
    echo "actual:   ${image_actual,,}" >&2
    exit 1
fi
echo "image SHA-256 verified: $image"

if ! validate_fetched_keys "$fetched"; then
    exit 1
fi
if ! fetched_source="$(field_value "$fetched" source false)"; then
    echo "error: refusing to flash: $fetched has no unique source field" >&2
    exit 1
fi
if ! fetched_artifact="$(field_value "$fetched" artifact false)"; then
    echo "error: refusing to flash: $fetched has no unique artifact field" >&2
    exit 1
fi
if ! fetched_commit="$(field_value "$fetched" commit false)"; then
    echo "error: refusing to flash: $fetched has no unique commit field" >&2
    exit 1
fi
if ! fetched_run_id="$(field_value "$fetched" run_id false)"; then
    echo "error: refusing to flash: $fetched has no unique run_id field" >&2
    exit 1
fi
if ! fetched_image_sha="$(field_value "$fetched" image_sha256 false)"; then
    echo "error: refusing to flash: $fetched has no unique image_sha256 field" >&2
    exit 1
fi
if [[ "$fetched_source" != "github-actions" ]]; then
    echo "error: refusing to flash: provenance source '$fetched_source' is not github-actions" >&2
    exit 1
fi
if [[ "$fetched_artifact" != "a30s-boot-artifacts" ]]; then
    echo "error: refusing to flash: provenance artifact '$fetched_artifact' is not a30s-boot-artifacts" >&2
    exit 1
fi
if [[ "${fetched_commit,,}" != "$current_head" ]]; then
    echo "error: refusing to flash: provenance commit '$fetched_commit' does not match current HEAD '$current_head'" >&2
    exit 1
fi
if [[ ! "$fetched_run_id" =~ ^[^[:space:]]+$ ]]; then
    echo "error: refusing to flash: provenance run_id '$fetched_run_id' is malformed" >&2
    exit 1
fi
if [[ ! "$fetched_image_sha" =~ ^[0-9a-fA-F]{64}$ ]] || [[ "${fetched_image_sha,,}" != "${image_actual,,}" ]]; then
    echo "error: refusing to flash: provenance image_sha256 '$fetched_image_sha' does not match image '${image_actual,,}'" >&2
    exit 1
fi
echo "fetch provenance verified: commit $fetched_commit run $fetched_run_id"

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

if ! marker_commit="$(field_value "$marker" commit true)"; then
    echo "error: refusing to flash: $marker has no unique commit field" >&2
    exit 1
fi
if ! marker_run_id="$(field_value "$marker" run_id true)"; then
    echo "error: refusing to flash: $marker has no unique run_id field" >&2
    exit 1
fi
if ! marker_image_sha="$(field_value "$marker" image_sha256 true)"; then
    echo "error: refusing to flash: $marker has no unique image_sha256 field" >&2
    exit 1
fi
if [[ "${marker_commit,,}" != "$current_head" ]]; then
    echo "error: refusing to flash: CI marker commit '$marker_commit' does not match current HEAD '$current_head'" >&2
    exit 1
fi
if [[ "${marker_commit,,}" != "${fetched_commit,,}" ]]; then
    echo "error: refusing to flash: CI marker commit '$marker_commit' does not match provenance commit '$fetched_commit'" >&2
    exit 1
fi
if [[ "$marker_run_id" != "$fetched_run_id" ]]; then
    echo "error: refusing to flash: CI marker run_id '$marker_run_id' does not match provenance run_id '$fetched_run_id'" >&2
    exit 1
fi
if [[ "${marker_image_sha,,}" != "${image_actual,,}" ]] || [[ "${fetched_image_sha,,}" != "${marker_image_sha,,}" ]]; then
    echo "error: refusing to flash: CI marker image_sha256 '$marker_image_sha' does not match provenance/image" >&2
    exit 1
fi
echo "CI marker matches fetched provenance and current HEAD"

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
