#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

# Convert an AArch64 kernel ELF to the raw arm64 Image form. QEMU passes a
# devicetree and an initrd only to raw Images, not to bare-metal ELF files.
set -euo pipefail

if [[ $# -ne 2 ]]; then
    echo "usage: $0 <kernel-elf> <output>" >&2
    exit 2
fi

objcopy_bin="${LLVM_OBJCOPY:-}"
if [[ -z "$objcopy_bin" ]]; then
    if command -v llvm-objcopy >/dev/null 2>&1; then
        objcopy_bin="$(command -v llvm-objcopy)"
    else
        sysroot="$(rustc --print sysroot)"
        objcopy_bin="$(find "$sysroot/lib/rustlib" -type f -name llvm-objcopy | head -n 1)"
    fi
fi
if [[ -z "$objcopy_bin" || ! -x "$objcopy_bin" ]]; then
    echo "error: llvm-objcopy not found; install the Rust llvm-tools component" >&2
    exit 1
fi

"$objcopy_bin" -O binary "$1" "$2"
