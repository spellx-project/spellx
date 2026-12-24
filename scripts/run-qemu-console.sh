#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

if [[ $# -ne 1 ]]; then
    echo "usage: $0 <aarch64|riscv64>" >&2
    exit 2
fi

arch="$1"
repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"

case "$arch" in
    aarch64)
        target="aarch64-unknown-none"
        features="qemu-virt-aarch64,console-shell"
        qemu_bin="qemu-system-aarch64"
        qemu_args=(-machine virt,gic-version=3 -cpu cortex-a53)
        ;;
    riscv64)
        target="riscv64gc-unknown-none-elf"
        features="qemu-virt-riscv64,console-shell"
        qemu_bin="qemu-system-riscv64"
        qemu_args=(-machine virt -cpu rv64)
        ;;
    *)
        echo "error: unsupported architecture '$arch'" >&2
        exit 2
        ;;
esac

if ! command -v "$qemu_bin" >/dev/null 2>&1; then
    echo "error: $qemu_bin not found" >&2
    exit 1
fi

cargo --config "$repo_root/.cargo/config.toml" build --manifest-path "$repo_root/Cargo.toml" \
    --package spellx-kernel --target "$target" --bin spellx --features "spellx-kernel/$features"

kernel="$repo_root/target/$target/debug/spellx"
initrd="$repo_root/target/$target/debug/initramfs.cpio"
log="$repo_root/target/qemu-console-$arch.log"
mkdir -p "$repo_root/target"
if [[ "$arch" == "aarch64" ]]; then
    raw="$repo_root/target/qemu-aarch64.bin"
    "$repo_root/scripts/raw-kernel-image.sh" "$kernel" "$raw"
    kernel="$raw"
fi

echo "$("$qemu_bin" --version | sed -n '1p')"

status=0
timeout "${QEMU_TIMEOUT:-8}" "$qemu_bin" \
    "${qemu_args[@]}" \
    -m 256M \
    -smp 4 \
    -display none \
    -monitor none \
    -serial stdio \
    -initrd "$initrd" \
    -kernel "$kernel" >"$log" 2>&1 || status=$?

cat "$log"

if [[ "$status" -ne 0 && "$status" -ne 124 ]]; then
    echo "error: qemu exited with unexpected status $status" >&2
    exit 1
fi

for expected in \
    "SpellX" \
    "console: keys=simulated" \
    "shell: ready" \
    "shell: select=help" \
    "shell: run=help" \
    "shell: help: volume up/down selects, power runs" \
    "shell: select=keys" \
    "shell: run=keys" \
    "shell: keys: volume up, volume down, power" \
    "shell: select=status" \
    "shell: run=status" \
    "shell: status: user console ready" \
    "shell: input closed" \
    "console: shell pass=true"; do
    if ! grep -qF -- "$expected" "$log"; then
        echo "error: expected console output not found: $expected" >&2
        exit 1
    fi
done

if grep -qF "console: shell pass=false" "$log"; then
    echo "error: console shell reported failure" >&2
    exit 1
fi

echo "console $arch passed"
