#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

# Starts the kernel in QEMU with its serial port on this terminal. Ctrl-A X ends QEMU.
# With --test, types commands into the port instead and compares the answers.

set -euo pipefail

if [[ $# -lt 1 || $# -gt 2 || "${2:---test}" != --test ]]; then
    echo "usage: $0 <aarch64|riscv64> [--test]" >&2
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
        ;;
    riscv64)
        target="riscv64gc-unknown-none-elf"
        features="qemu-virt-riscv64"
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

# shellcheck source=scripts/selftest-lib.sh
source "$repo_root/scripts/selftest-lib.sh"

mkdir -p "$repo_root/target"
initrd="$repo_root/target/qemu-terminal-$arch.cpio"
export SPELLX_INITRAMFS_OUT="$initrd"
cargo --config "$repo_root/.cargo/config.toml" build --manifest-path "$repo_root/Cargo.toml" \
    --package spellx-kernel --target "$target" --bin spellx --features "spellx-kernel/$features"

kernel="$repo_root/target/$target/debug/spellx"
log="$repo_root/target/qemu-terminal-$arch.log"
if [[ "$arch" == "aarch64" ]]; then
    raw="$repo_root/target/qemu-aarch64.bin"
    "$repo_root/scripts/raw-kernel-image.sh" "$kernel" "$raw"
    kernel="$raw"
fi
make_disks "qemu-terminal-$arch" "$initrd"
qemu_args+=(-m 256M -smp 4 -display none "${disk_args[@]}" -initrd "$initrd" -kernel "$kernel")

if [[ $# -eq 1 ]]; then
    exec "$qemu_bin" "${qemu_args[@]}" -serial mon:stdio
fi

timeout_seconds="${QEMU_TIMEOUT:-60}"
coproc qemu { exec timeout "$timeout_seconds" "$qemu_bin" "${qemu_args[@]}" -monitor none \
    -serial stdio 2>&1; }
exec 3<&"${qemu[0]}" 4>&"${qemu[1]}"
pid="$qemu_PID"
trap 'kill "$pid" 2>/dev/null || true' EXIT
: >"$log"

# wait_for <text>
#
# Waits until the text comes.
seen=""
wait_for() {
    local more
    while [[ "$seen" != *"$1"* ]]; do
        # The last line has no end, so this also takes what there is after a moment.
        more=""
        if ! IFS= read -r -d '' -n 4096 -t 0.2 more <&3 && [[ -z "$more" ]] &&
            ! kill -0 "$pid" 2>/dev/null; then
            echo "error: the terminal did not answer with: $1" >&2
            tail -n 40 "$log" >&2
            exit 1
        fi
        printf '%s' "$more" >>"$log"
        seen+="${more//$'\r'/}"
    done
}

# expect <text>
#
# Waits until the text comes and forgets everything up to it.
expect() {
    wait_for "$1"
    seen="${seen#*"$1"}"
}

type_keys() {
    printf '%b' "$1" >&4
}

# The menu starts at the same time, and its lines must not come between the answers.
wait_for $' height=240\n'
expect "SpellX. Type help for a list of commands."
expect "> "

# An echo after a correction with the backspace key and an arrow.
type_keys 'ecgi\x7f\x7fho\x1b[A two  words\r'
expect $'two  words\ntwo  words\n> '
type_keys 'help\r'
expect "run <program>"
expect "> "
type_keys 'nonsense\r'
expect $'nonsense\nunknown, try help\n> '
type_keys 'uptime\r'
expect " min "
expect "> "

# CPUs.
type_keys 'cpus off 2\rcpus off 0\rcpus\r'
expect $'cpus off 0\nthe first one stays on\n> '
expect $'1: on, '
expect $'2: off, '
expect "> "
type_keys 'cpus on 2\rcpus on 7\rcpus\r'
expect $'cpus on 7\nnot found\n> '
expect $'2: on, '
expect "> "

# Files.
type_keys 'ls\r'
expect $'ls\nnot found\n> '
type_keys 'disks\r'
expect "selftest-files, disk "
expect "> "
type_keys 'use selftest-files\rls\r'
expect $'initramfs.cpio\nlink@\nnumbers/\npipe\nprograms/\n> '
type_keys 'cat numbers/217\r'
expect $'cat numbers/217\n217\n> '
type_keys 'cat numbers\r'
expect $'cat numbers\nthis is a folder\n> '
type_keys 'use selftest-lz4\rls /programs/\r'
expect $'ls /programs/\nchild\n> '

# A program answers, learns that nothing more comes, and is ended by force. All of it is typed
# ahead at once.
type_keys 'run hello\rworld\r\x04run hello\r\x03echo done\r'
expect $'hello, world\n'
expect $'^C\n'
expect $'> echo done\ndone\n> '
type_keys 'run /programs/child\r'
expect $'\n> '
type_keys 'run nothing\r'
expect $'run nothing\nnot found\n> '

# What was typed is not in the memory that survives a crash, so it is not in the log either.
type_keys 'secret\x03'
expect $'secret^C\n> '

# More at once than the port has room for.
for number in {100..160}; do
    type_keys "echo $number\\r"
done
for number in {100..160}; do
    expect $'\n'"$number"$'\n> '
done

if grep -aq "init: .* crashed" "$log"; then
    echo "error: a program has crashed" >&2
    exit 1
fi
echo "terminal $arch passed"
