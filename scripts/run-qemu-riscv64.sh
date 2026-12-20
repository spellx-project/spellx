#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

cargo build --manifest-path "$repo_root/Cargo.toml" --package spellx-kernel --target riscv64gc-unknown-none-elf --bin spellx

kernel="$repo_root/target/riscv64gc-unknown-none-elf/debug/spellx"
log="$repo_root/target/qemu-riscv64.log"
mkdir -p "$repo_root/target"

status=0
timeout "${QEMU_TIMEOUT:-5}" qemu-system-riscv64 \
    -machine virt \
    -cpu rv64 \
    -m 128M \
    -smp 1 \
    -display none \
    -monitor none \
    -serial stdio \
    -bios none \
    -kernel "$kernel" >"$log" 2>&1 || status=$?

cat "$log"

if ! grep -q "SpellX" "$log"; then
    echo "error: SpellX output not found in QEMU log" >&2
    exit 1
fi

# 124 means the kernel halted until timeout, which is the expected boot outcome.
if [[ "$status" -ne 0 && "$status" -ne 124 ]]; then
    echo "error: qemu exited with unexpected status $status" >&2
    exit 1
fi
