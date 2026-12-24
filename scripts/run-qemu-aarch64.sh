#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"

qemu_bin="qemu-system-aarch64"
if ! command -v "$qemu_bin" >/dev/null 2>&1; then
    echo "error: $qemu_bin not found; install QEMU (for example the qemu-system-arm package)" >&2
    exit 1
fi

cargo --config "$repo_root/.cargo/config.toml" build --manifest-path "$repo_root/Cargo.toml" --package spellx-kernel --target aarch64-unknown-none --bin spellx --features qemu-virt-aarch64

kernel="$repo_root/target/aarch64-unknown-none/debug/spellx"
log="$repo_root/target/qemu-aarch64.log"
mkdir -p "$repo_root/target"

qemu_version="$("$qemu_bin" --version | sed -n '1p')"
echo "$qemu_version"

status=0
timeout "${QEMU_TIMEOUT:-5}" "$qemu_bin" \
    -machine virt,gic-version=3 \
    -cpu cortex-a53 \
    -m 128M \
    -smp 4 \
    -display none \
    -monitor none \
    -serial stdio \
    -kernel "$kernel" >"$log" 2>&1 || status=$?

cat "$log"

if ! grep -q "SpellX" "$log"; then
    echo "error: SpellX output not found in QEMU log" >&2
    exit 1
fi

if ! grep -qF -- "no init found" "$log"; then
    echo "error: a boot without an initramfs did not report the missing init" >&2
    exit 1
fi

if ! grep -qF -- "smp: cpus=4 online=4 started=3 already_online=0 failed=0" "$log"; then
    echo "error: expected four-CPU SMP startup line not found" >&2
    exit 1
fi

# 124 means the kernel halted until timeout, which is the expected boot outcome.
if [[ "$status" -ne 0 && "$status" -ne 124 ]]; then
    echo "error: qemu exited with unexpected status $status" >&2
    exit 1
fi
