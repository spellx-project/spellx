#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

if [[ $# -ne 1 ]]; then
    echo "usage: $0 <aarch64|riscv64>" >&2
    exit 2
fi

arch="$1"
light_load="${SELFTEST_LIGHT_LOAD:-0}"
repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"

case "$arch" in
    aarch64)
        target="aarch64-unknown-none"
        features="qemu-virt-aarch64"
        qemu_bin="qemu-system-aarch64"
        qemu_args=(-machine virt,gic-version=3 -cpu "${SELFTEST_CPU:-cortex-a53}")
        ;;
    riscv64)
        target="riscv64gc-unknown-none-elf"
        features="qemu-virt-riscv64"
        qemu_bin="qemu-system-riscv64"
        qemu_args=(-machine virt -cpu "${SELFTEST_CPU:-rv64}")
        ;;
    *)
        echo "error: unsupported architecture '$arch'" >&2
        exit 2
        ;;
esac

if [[ "$light_load" == "1" ]]; then
    features="$features,selftest-light-load"
    busy_cpus=1
else
    busy_cpus=3
fi

for tool in "$qemu_bin" sfdisk mkfs.erofs; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "error: $tool not found" >&2
        exit 1
    fi
done

profile="${SELFTEST_PROFILE:-dev}"
case "$profile" in
    dev) output="debug" ;;
    release) output="release" ;;
    *)
        echo "error: unsupported profile '$profile'" >&2
        exit 2
        ;;
esac

cargo --config "$repo_root/.cargo/config.toml" build --manifest-path "$repo_root/Cargo.toml" --package spellx-kernel \
    --target "$target" --bin spellx --features "$features,selftest" --profile "$profile"

kernel="$repo_root/target/$target/$output/spellx"
initrd="$repo_root/target/$target/$output/initramfs.cpio"
log="$repo_root/target/qemu-selftest-$arch.log"
mkdir -p "$repo_root/target"
if [[ "$arch" == "aarch64" ]]; then
    raw="$repo_root/target/qemu-aarch64.bin"
    "$repo_root/scripts/raw-kernel-image.sh" "$kernel" "$raw"
    kernel="$raw"
fi

# Two disks for the storage tests. Both hold a copy of the initramfs, once in a partition
# and once as a file, which the kernel compares with the one in memory. The files are
# compressed on the first disk, whose last partition is for the power cut test. The second
# one is read-only, and its first partition table is damaged.
disk="$repo_root/target/qemu-selftest-$arch.img"
locked="$repo_root/target/qemu-selftest-$arch-locked.img"
writes="$repo_root/target/qemu-selftest-$arch-writes.log"
rm -f "$disk" "$locked" "$writes"
truncate -s 20M "$disk"
truncate -s 16M "$locked"
: >"$writes"
files="$(mktemp -d)"
trap 'rm -rf "$files"' EXIT
mkdir -p "$files/tree/numbers"
cp "$initrd" "$files/tree/initramfs.cpio"
for number in {1..300}; do
    echo "$number" >"$files/tree/numbers/$number"
done
mkfs.erofs --quiet "$files/plain" "$files/tree"
mkfs.erofs --quiet -zlz4hc -C65536 "$files/lz4" "$files/tree"
printf '%s\n' 'label: gpt' \
    'start=2048, size=16384, name="selftest-read"' \
    'start=18432, size=8192, name="selftest-write"' \
    'start=26624, size=6000, name="selftest-lz4"' \
    'start=34816, size=4096, name="selftest-journal"' | sfdisk --quiet "$disk"
printf '%s\n' 'label: gpt' 'start=2048, size=16384, name="selftest-locked"' \
    'start=18432, size=14000, name="selftest-files"' |
    sfdisk --quiet "$locked"
dd if="$initrd" of="$disk" bs=1M seek=1 conv=notrunc status=none
dd if="$initrd" of="$locked" bs=1M seek=1 conv=notrunc status=none
dd if="$files/lz4" of="$disk" bs=512 seek=26624 conv=notrunc status=none
dd if="$files/plain" of="$locked" bs=512 seek=18432 conv=notrunc status=none
dd if=/dev/zero of="$locked" bs=512 seek=1 count=1 conv=notrunc status=none

echo "$("$qemu_bin" --version | sed -n '1p')"

# Stop QEMU as soon as the verdict is printed; the timeout only catches hangs.
status=0
: >"$log"
stdin="$(mktemp -u)"
mkfifo "$stdin"
exec 3<>"$stdin"
rm -f "$stdin"
timeout "${QEMU_TIMEOUT:-60}" "$qemu_bin" \
    "${qemu_args[@]}" \
    -m "${SELFTEST_MEMORY:-256M}" \
    -smp 4 \
    -display none \
    -monitor none \
    -serial stdio \
    -initrd "$initrd" \
    -global virtio-mmio.force-legacy=false \
    -blockdev "driver=file,filename=$disk,node-name=disk-file,cache.no-flush=on" \
    -blockdev "driver=file,filename=$writes,node-name=writes,cache.no-flush=on" \
    -blockdev driver=blklogwrites,file=disk-file,log=writes,node-name=disk \
    -device virtio-blk-device,drive=disk \
    -drive "if=none,id=locked,format=raw,readonly=on,file=$locked" \
    -device virtio-blk-device,drive=locked \
    -kernel "$kernel" >"$log" 2>&1 <&3 &
qemu_pid=$!
# A key sent before the driver has set up the UART would be lost.
key_sent=0
while kill -0 "$qemu_pid" 2>/dev/null; do
    if grep -qaE '^SELFTEST (PASS|FAIL)' "$log"; then
        kill "$qemu_pid" 2>/dev/null || true
        break
    fi
    if [[ "$key_sent" == 0 ]] && grep -qa '^selftest: echo ready' "$log"; then
        printf 'Z' >&3
        key_sent=1
    fi
    sleep 0.5
done
wait "$qemu_pid" || status=$?

cat "$log"

if [[ "$status" -ne 0 && "$status" -ne 124 && "$status" -ne 143 ]]; then
    echo "error: qemu exited with unexpected status $status" >&2
    exit 1
fi

for expected in \
    "SpellX" \
    "selftest: boot runtime_base=" \
    "selftest: memory regions=" \
    "selftest: irq controller=" \
    "selftest: smp cpus=4 online=4 started=3 already_online=0 failed=0 pass=true" \
    "selftest: ipi target=" \
    "selftest: timer frequency_hz=" \
    "selftest: sleep elapsed_us=" \
    "selftest: timer interval ticks=" \
    "selftest: timer interval busy_cpus=" \
    "selftest: echo ready" \
    "selftest: echo Z" \
    "selftest: echo ok=true" \
    "selftest: alloc " \
    "restored=true" \
    "selftest: stack size=" \
    "selftest: cpu stacks kernel_peak=" \
    "user: init started" \
    "user: init spawned child" \
    "user: init sent message with handle" \
    "user: init got reply" \
    "user: init saw peer close" \
    "user: init child exited" \
    "user: init exiting" \
    "selftest: user init pass=true" \
    "selftest: rights reduction pass=true" \
    "selftest: stale handle rejection pass=true" \
    "selftest: handle transfer pass=true" \
    "selftest: oversized message rejected pass=true" \
    "selftest: bad user pointer rejected pass=true" \
    "selftest: peer closed notice pass=true" \
    "selftest: ring completion pass=true" \
    "selftest: ring write read pass=true" \
    "selftest: ring out of order pass=true" \
    "selftest: ring full pass=true" \
    "selftest: ring results wait for room pass=true" \
    "selftest: ring timeout and cancel pass=true" \
    "selftest: ring closed objects pass=true" \
    "selftest: ring event wait pass=true" \
    "selftest: ring handle transfer pass=true" \
    "selftest: user selftests pass=true" \
    "selftest: boot initramfs pass=true" \
    "selftest: init loader missing=true malformed=true write_execute=true pass=true" \
    "selftest: display full_us=" \
    "rejected=true reclaimed=true pass=true" \
    "selftest: input queue delivered=8 lost=1 dropped=2 scope=true pass=true" \
    "selftest: mapping address reuse pass=true" \
    "selftest: unmap shared online=4 shootdowns=" \
    "acks=4 pass=true" \
    "selftest: channel ping across cpus pass=true" \
    "selftest: lists of waiting processes pass=true" \
    "selftest: exit during reads pass=true" \
    "selftest: program timers pass=true" \
    "selftest: shell restart pass=true" \
    "user fault:" \
    "selftest: user fault isolation pass=true" \
    "selftest: user registers pass=true" \
    "selftest: kernel tasks finished=" \
    "selftest: many sleeps polls=" \
    "selftest: lock order kinds=" \
    "selftest: dma cache maintenance pass=true" \
    "latency: process_us=" \
    "selftest: latency measured pass=true" \
    "selftest: malformed system calls pass=true" \
    "partitions: 2, read-only, first copy of the table damaged" \
    "selftest: disks count=2 " \
    "write_refused=true pass=true" \
    "selftest: files image=selftest-files " \
    "selftest: files image=selftest-lz4 " \
    "started=true pass=true" \
    "selftest: programs on disks pass=true" \
    "selftest: journals pass=true" \
    "selftest: task stacks size=" \
    "selftest: cpu protections checked=4 lost=0 pass=true" \
    "selftest: memory exhaustion pass=true" \
    "selftest: damaged programs pass=true" \
    "selftest: user preemption pass=true" \
    "selftest: late start of a time slice pass=true" \
    "selftest: placement " \
    "selftest: scheduler " \
    "selftest: user memory free_before=" \
    "selftest: watchdog " \
    "SELFTEST PASS"; do
    if ! grep -qF -- "$expected" "$log"; then
        echo "error: expected selftest output not found: $expected" >&2
        exit 1
    fi
done

if ! grep -qE 'selftest: stack size=[1-9][0-9]* peak=[1-9][0-9]* pass=true' "$log"; then
    echo "error: stack selftest did not report a passing measured peak" >&2
    exit 1
fi

if ! grep -qE 'selftest: timer frequency_hz=[1-9][0-9]* interrupts=[1-9][0-9]*' "$log"; then
    echo "error: timer selftest did not report frequency and interrupt firing" >&2
    exit 1
fi

if ! grep -qE 'selftest: timer interval ticks=300 observed=300 period_ticks=[1-9][0-9]* min_ticks=[0-9]+ max_ticks=[0-9]+ mean_ticks=[0-9]+ stddev_ticks=[0-9]+ spread_ticks=[0-9]+ late_count=[0-9]+ off_count=[0-9]+ missing=false pass=true' "$log"; then
    echo "error: timer interval selftest did not report passing statistics" >&2
    exit 1
fi

if ! grep -qE "selftest: timer interval busy_cpus=${busy_cpus} ticks=300 observed=300 period_ticks=[1-9][0-9]* min_ticks=[0-9]+ max_ticks=[0-9]+ mean_ticks=[0-9]+ stddev_ticks=[0-9]+ spread_ticks=[0-9]+ late_count=[0-9]+ off_count=[0-9]+ missing=false pass=true" "$log"; then
    echo "error: busy timer interval selftest did not report passing statistics" >&2
    exit 1
fi

ipi_lines="$(grep -cE '^selftest: ipi target=[0-9]+ latency_ticks=[0-9]+ latency_us=[0-9]+ pass=true$' "$log" || true)"
if [[ "$ipi_lines" -ne 3 ]]; then
    echo "error: expected three passing IPI latency lines, found $ipi_lines" >&2
    exit 1
fi

if ! grep -qE '^selftest: scheduler preemptions=[1-9][0-9]* promotions=[0-9]+ migrations=[0-9]+ small_placements=[1-9][0-9]* tickless_idle=[1-9][0-9]* pass=true$' "$log"; then
    echo "error: scheduler selftest did not report preemption and tickless idle" >&2
    exit 1
fi

if ! grep -qE '^selftest: placement online=4 small_cpus=4 high_cpus=4 min_capacity=[1-9][0-9]* max_capacity=[1-9][0-9]* placed_small=true promoted=false pass=true$' "$log"; then
    echo "error: placement selftest did not report small-CPU placement" >&2
    exit 1
fi

if ! grep -qE 'selftest: user memory free_before=[1-9][0-9]* free_after=[1-9][0-9]* objects_before=[1-9][0-9]* objects_after=[1-9][0-9]* pass=true' "$log"; then
    echo "error: userspace frame accounting did not report full restoration" >&2
    exit 1
fi

# What the kernel wrote has to be on the disk and not only in its own memory.
if [[ "$(dd if="$disk" bs=512 skip=18432 count=1 status=none | head -c 18)" != "written by SpellX" ]]; then
    echo "error: the disk does not contain what the selftest wrote" >&2
    exit 1
fi

# QEMU has logged every write and flush. No power cut may cost a program what it had flushed.
cargo run --quiet --manifest-path "$repo_root/Cargo.toml" --package storage \
    --example power_cuts -- "$writes" 34816 4096

if grep -qF "SELFTEST FAIL" "$log"; then
    echo "error: selftest reported failure" >&2
    exit 1
fi

echo "selftest $arch passed"
