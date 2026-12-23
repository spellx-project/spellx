#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"

qemu_bin="qemu-system-aarch64"
if ! command -v "$qemu_bin" >/dev/null 2>&1; then
    echo "error: $qemu_bin not found; install QEMU (for example the qemu-system-arm package)" >&2
    exit 1
fi

SPELLX_AUTO_REBOOT_SECONDS=1 cargo --config "$repo_root/.cargo/config.toml" build --manifest-path "$repo_root/Cargo.toml" --package spellx-kernel \
    --target aarch64-unknown-none --bin spellx \
    --features qemu-virt-aarch64,a30s-probe

kernel="$repo_root/target/aarch64-unknown-none/debug/spellx"
log="$repo_root/target/qemu-probe.log"
mkdir -p "$repo_root/target"

echo "$("$qemu_bin" --version | sed -n '1p')"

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

if [[ "$status" -ne 0 && "$status" -ne 124 ]]; then
    echo "error: qemu exited with unexpected status $status" >&2
    exit 1
fi

for expected in \
    "SpellX" \
    "cpu: count=4 boot=0" \
    "probe: runtime_base=0x40000000 entry_el=" \
    "dtb_pointer=0x" \
    "probe: ramoops record written" \
    "probe: auto-reboot in 1s" \
    "probe: resetting through PSCI"; do
    if ! grep -qF -- "$expected" "$log"; then
        echo "error: expected probe output not found: $expected" >&2
        exit 1
    fi
done

echo "probe qemu boot passed"
