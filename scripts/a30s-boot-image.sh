#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

usage() {
    cat <<'EOF'
usage: scripts/a30s-boot-image.sh [options]

Build an Android boot v0 image for the Galaxy A30s from a built arm64 Linux
Image or ELF64 little-endian AArch64 executable. ELF kernels are converted to
raw Image bytes by bootimg. This script never talks to the phone.

Defaults match the backed-up current BOOT image (working Linux/uniLoader
droidloom, not stock Android):
  kernel       ${A30S_KERNEL:-target/aarch64-unknown-none/debug/spellx}
  output       ${A30S_BOOT_IMAGE:-target/a30s/boot.img}
  header       version 0, page size 2048, 1632-byte header padded to a page
  addresses    kernel 0x10008000, ramdisk 0x11000000, second 0x0,
               tags 0x10000100
  os_version   0x1a00017b, empty name and command line
  no dtb or recovery_dtbo header fields
  ramdisk      empty unless --ramdisk is passed

Options are passed to the bootimg build command after the defaults, so a later
option overrides the matching default:
  --template PATH        optional reference BOOT image for trailer/header checks
  --device-toml PATH     optional [boot_image] metadata file
  --ramdisk PATH         optional ramdisk payload
  --dtb PATH             optional DTB; pair with --dtb-mode and --dtb-offset
  --header-version N     override the default header version 0
  --page-size N          override the default page size 2048
  --kernel-addr N        override the default kernel address
  --ramdisk-addr N       override the default ramdisk address
  --second-addr N        override the default second stage address
  --tags-addr N          override the default tags address
  --os-version N         override the default os_version
  --name TEXT            override the empty default name
  --cmdline TEXT         override the empty default command line
  --dtb-mode MODE        separate|appended|none (default none)
  --dtb-offset N         offset for an appended DTB
  --trailer PATH         trailing bytes after the image pages
  --no-trailer           drop any trailer inherited from a template
  --allow-header-change  allow repack differences from a template

The kernel may be a raw arm64 Linux Image or an ELF64 little-endian AArch64
executable whose layout starts with a valid arm64 Linux Image header. After
building, the script runs bootimg check to verify the layout and SHA-1 id.
EOF
}

repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"

kernel="${A30S_KERNEL:-$repo_root/target/aarch64-unknown-none/debug/spellx}"
output="${A30S_BOOT_IMAGE:-$repo_root/target/a30s/boot.img}"

# Resolve user-supplied --kernel and --output before checking inputs or
# creating directories. Options that take values are skipped so their values
# cannot be mistaken for script options.
user_kernel=false
user_args=("$@")
index=0
while [[ $index -lt ${#user_args[@]} ]]; do
    arg="${user_args[$index]}"
    case "$arg" in
        -h|--help)
            usage
            exit 0
            ;;
        --kernel)
            if [[ $((index + 1)) -ge ${#user_args[@]} ]]; then
                echo "error: --kernel requires a path" >&2
                exit 2
            fi
            kernel="${user_args[$((index + 1))]}"
            user_kernel=true
            index=$((index + 2))
            ;;
        --kernel=*)
            kernel="${arg#*=}"
            user_kernel=true
            index=$((index + 1))
            ;;
        --output)
            if [[ $((index + 1)) -ge ${#user_args[@]} ]]; then
                echo "error: --output requires a path" >&2
                exit 2
            fi
            output="${user_args[$((index + 1))]}"
            index=$((index + 2))
            ;;
        --output=*)
            output="${arg#*=}"
            index=$((index + 1))
            ;;
        --template|--device-toml|--ramdisk|--dtb|--header-version|--page-size|--kernel-addr|--ramdisk-addr|--second-addr|--tags-addr|--dtb-addr|--os-version|--name|--cmdline|--dtb-mode|--dtb-offset|--appended-dtb-offset|--trailer|--second|--recovery-dtbo)
            index=$((index + 2))
            ;;
        *)
            index=$((index + 1))
            ;;
    esac
done

if ! command -v cargo >/dev/null 2>&1; then
    echo "error: cargo not found; install the pinned Rust toolchain" >&2
    exit 1
fi

if [[ ! -f "$kernel" ]]; then
    echo "error: kernel image not found at $kernel" >&2
    if [[ "$user_kernel" == false ]]; then
        echo "hint: build the aarch64 SpellX kernel ELF first, or pass --kernel PATH (raw Image or ELF)" >&2
    fi
    exit 1
fi

cargo --config "$repo_root/.cargo/config.toml" build --quiet --manifest-path "$repo_root/Cargo.toml" --package bootimg
tool="${CARGO_TARGET_DIR:-$repo_root/target}/debug/bootimg"
if [[ ! -x "$tool" ]]; then
    echo "error: bootimg tool not found at $tool after cargo build" >&2
    exit 1
fi

# Defaults come first and user options are appended afterwards; bootimg applies
# repeated options last-wins, so the resolved kernel and output above match the
# values bootimg will actually use.
args=(
    --kernel "$kernel"
    --output "$output"
    --header-version 0
    --page-size 2048
    --kernel-addr 0x10008000
    --ramdisk-addr 0x11000000
    --second-addr 0x0
    --tags-addr 0x10000100
    --os-version 0x1a00017b
    --name ""
    --cmdline ""
    --dtb-mode none
)
args+=("$@")

mkdir -p "$(dirname "$output")"

if ! "$tool" build "${args[@]}"; then
    echo "error: boot image build failed" >&2
    exit 1
fi

if ! "$tool" check --require-kernel-header "$output"; then
    echo "error: built boot image failed validation" >&2
    exit 1
fi

echo "boot image built and checked; only images fetched from a successful main CI run with scripts/a30s-fetch-image.sh have the sidecars scripts/a30s-flash.sh requires before flashing."
