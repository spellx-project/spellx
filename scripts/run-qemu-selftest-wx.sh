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
        features="qemu-virt-aarch64"
        qemu_bin="qemu-system-aarch64"
        qemu_args=(-machine virt,gic-version=3 -cpu cortex-a53)
        fault_pattern='^fault: data abort (permission) at 0x'
        ;;
    riscv64)
        target="riscv64gc-unknown-none-elf"
        features="qemu-virt-riscv64"
        qemu_bin="qemu-system-riscv64"
        qemu_args=(-machine virt -cpu rv64)
        fault_pattern='^fault: store page fault (permission) at 0x'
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

cargo --config "$repo_root/.cargo/config.toml" build --manifest-path "$repo_root/Cargo.toml" --package spellx-kernel \
    --target "$target" --bin spellx --features "$features,selftest-wx"

kernel="$repo_root/target/$target/debug/spellx"
if [[ "$arch" == aarch64 ]]; then
    # QEMU passes the command line only to a kernel that is no ELF file.
    "$repo_root/scripts/raw-kernel-image.sh" "$kernel" "$kernel.bin"
    kernel="$kernel.bin"
fi
mkdir -p "$repo_root/target"

echo "$("$qemu_bin" --version | sed -n '1p')"

# Starts the kernel, which writes to one read-only place, and checks its report.
check_write() {
    local option="$1" name="$2" log="$repo_root/target/qemu-selftest-wx-$arch-$2.log" status=0
    set +e
    timeout "${QEMU_TIMEOUT:-8}" "$qemu_bin" \
        "${qemu_args[@]}" \
        -m 128M \
        -smp 4 \
        -display none \
        -monitor none \
        -serial stdio \
        -append "write=$option log=error" \
        -kernel "$kernel" >"$log" 2>&1
    status=$?
    set -e

    cat "$log"

    if [[ "$status" -ne 0 && "$status" -ne 124 ]]; then
        echo "error: qemu exited with unexpected status $status" >&2
        exit 1
    fi

    if ! grep -qF -- "selftest: writing $name" "$log"; then
        echo "error: the write to $name did not start" >&2
        exit 1
    fi

    local fault_lines
    fault_lines="$(grep -c "$fault_pattern" "$log" || true)"
    if [[ "$fault_lines" -ne 1 ]]; then
        echo "error: expected exactly one permission fault report line, found $fault_lines" >&2
        exit 1
    fi

    # The command line hides this message, so it shows only after the report.
    if ! sed '1,/^messages that the console has not shown:/d' "$log" | grep -qF "] memory: total=" ||
        [[ "$(grep -cF "] memory: total=" "$log")" -ne 1 ]]; then
        echo "error: the hidden messages are not where they should be" >&2
        exit 1
    fi

    if grep -qF "the write did not fault" "$log"; then
        echo "error: the write to $name was not rejected" >&2
        exit 1
    fi

    # The report names the function that wrote and the ones that called it.
    if ! grep -aA3 '^backtrace:' "$log" | grep ' framework::mm::kernel::selftest_write_read_only+0x' >/dev/null \
        || ! grep -aA12 '^backtrace:' "$log" | grep ' spellx_entry+0x' >/dev/null; then
        echo "error: the backtrace does not lead from the write to the entry of the kernel" >&2
        exit 1
    fi
}

check_write text Text
check_write page-table PageTable
check_write sealed Sealed

echo "selftest-wx $arch passed"
