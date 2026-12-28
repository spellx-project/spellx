#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

if [[ $# -ne 1 ]]; then
    echo "usage: $0 <aarch64|riscv64>" >&2
    exit 2
fi

arch="$1"
light_load="${SELFTEST_LIGHT_LOAD:-0}"
cpus=4
repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"

case "$arch" in
    aarch64)
        target="aarch64-unknown-none"
        features="qemu-virt-aarch64"
        if [[ "${SELFTEST_GIC:-3}" == 2 ]]; then
            features="qemu-virt-aarch64-gic-v2"
        fi
        qemu_bin="qemu-system-aarch64"
        qemu_args=(-machine "virt,gic-version=${SELFTEST_GIC:-3}" -cpu "${SELFTEST_CPU:-cortex-a53}")
        ;;
    riscv64)
        target="riscv64gc-unknown-none-elf"
        features="qemu-virt-riscv64"
        qemu_bin="qemu-system-riscv64"
        qemu_args=(-machine virt -cpu "${SELFTEST_CPU:-rv64}")
        if [[ "${SELFTEST_CPU:-}" == u74 ]]; then
            # The SiFive U74 of the VisionFive 2. All that rv64 has beyond it is off.
            cpu="rv64,zba=on,zbb=on,sstc=off,svpbmt=off,svadu=off,svinval=off,svnapot=off"
            cpu+=",h=off,zbc=off,zbs=off,zfa=off,zawrs=off,zicbom=off,zicboz=off"
            cpu+=",sv48=off,sv57=off"
            qemu_args=(-machine virt -cpu "$cpu")
            cpus=5
        fi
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
if [[ "${SELFTEST_NO_AFFINITY_INFO:-0}" == "1" ]]; then
    features="$features,selftest-no-affinity-info"
fi
if [[ "${SELFTEST_ALREADY_ON_FOREVER:-0}" == "1" ]]; then
    features="$features,selftest-already-on-forever"
fi

if ! command -v "$qemu_bin" >/dev/null 2>&1; then
    echo "error: $qemu_bin not found" >&2
    exit 1
fi
# shellcheck source=scripts/selftest-lib.sh
source "$repo_root/scripts/selftest-lib.sh"

profile="${SELFTEST_PROFILE:-dev}"
case "$profile" in
    dev) output="debug" ;;
    release) output="release" ;;
    *)
        echo "error: unsupported profile '$profile'" >&2
        exit 2
        ;;
esac

# A build without the selftest would put a smaller archive into the usual place.
initrd="$repo_root/target/qemu-selftest-$arch.cpio"
export SPELLX_INITRAMFS_OUT="$initrd"
cargo --config "$repo_root/.cargo/config.toml" build --manifest-path "$repo_root/Cargo.toml" --package spellx-kernel \
    --target "$target" --bin spellx --features "$features,selftest" --profile "$profile"

kernel="$repo_root/target/$target/$output/spellx"
log="$repo_root/target/qemu-selftest-$arch.log"
mkdir -p "$repo_root/target"
if [[ "$arch" == "aarch64" ]]; then
    raw="$repo_root/target/qemu-aarch64.bin"
    "$repo_root/scripts/raw-kernel-image.sh" "$kernel" "$raw"
    kernel="$raw"
fi

make_disks "qemu-selftest-$arch" "$initrd"

if [[ "$cpus" == 5 ]]; then
    # The first CPU of that chip is a small one that no kernel can use.
    dtb="$repo_root/target/qemu-selftest-$arch-u74.dtb"
    "$qemu_bin" "${qemu_args[@]}" -machine dumpdtb="$dtb" -m "${SELFTEST_MEMORY:-256M}" \
        -smp "$cpus" -display none -monitor none -serial none 2>/dev/null
    fdtput -t s "$dtb" /cpus/cpu@0 status disabled
    fdtput -t s "$dtb" /cpus/cpu@0 riscv,isa rv64imac_zicntr_zicsr_zifencei_zihpm_zba_zbb
    qemu_args+=(-dtb "$dtb")
fi

echo "$("$qemu_bin" --version | sed -n '1p')"

run_until_verdict "$log" "$qemu_bin" \
    "${qemu_args[@]}" \
    -m "${SELFTEST_MEMORY:-256M}" \
    -smp "$cpus" \
    -display none \
    -monitor none \
    -serial stdio \
    -initrd "$initrd" \
    "${disk_args[@]}" \
    -kernel "$kernel"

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
    "selftest: read-only memory tables=" \
    "released=true pass=true" \
    "writable=0 pass=true" \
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
    "selftest: calls behind an interrupt pass=true" \
    "selftest: stuck cpu found_ms=" \
    "selftest: many sleeps polls=" \
    "selftest: lock order kinds=" \
    "selftest: dma cache maintenance pass=true" \
    "latency: process_us=" \
    "selftest: latency measured pass=true" \
    "selftest: malformed system calls pass=true" \
    "partitions: 2, read-only, first copy of the table damaged" \
    "selftest: disks count=3 " \
    "write_refused=true pass=true" \
    "latency: sha256_mb_per_s=" \
    "selftest: files image=selftest-files checked=false " \
    "selftest: files image=selftest-lz4 checked=false " \
    "selftest: files image=selftest-lz4 checked=true " \
    "started=true pass=true" \
    "selftest: programs on disks pass=true" \
    "selftest: interrupts of disks pass=true" \
    "selftest: programs on files pass=true" \
    "selftest: no memory failures=" \
    "selftest: journals pass=true" \
    "selftest: task stacks size=" \
    "selftest: cpu protections checked=4 lost=0 pass=true" \
    "selftest: threads code=0 pass=true" \
    "selftest: priorities of threads code=0 " \
    "selftest: reserved time code=0 pass=true" \
    "selftest: chosen cpus code=0 pass=true" \
    "selftest: cpus in use code=0 pass=true" \
    "selftest: watching programs code=0 pass=true" \
    "failed=0 one=true pass=true" \
    "selftest: random numbers code=0 pass=true" \
    "selftest: random start pass=true" \
    "selftest: memory exhaustion pass=true" \
    "selftest: programs without a handle pass=true" \
    "selftest: ending programs code=0 pass=true" \
    "selftest: damaged programs pass=true" \
    "selftest: user preemption pass=true" \
    "selftest: late start of a time slice pass=true" \
    "selftest: placement " \
    "selftest: programs spread over cpus programs=" \
    "selftest: full tables code=0 pass=true" \
    "selftest: lent handles code=0 pass=true" \
    "selftest: shares of groups code=0 pass=true" \
    "selftest: scheduler " \
    "selftest: user memory free_before=" \
    "selftest: watchdog " \
    "SELFTEST PASS"; do
    if ! grep -qF -- "$expected" "$log"; then
        echo "error: expected selftest output not found: $expected" >&2
        exit 1
    fi
done
if [[ "$cpus" == 5 ]]; then
    for expected in "timer: frequency_hz=10000000 set_through=SBI" "svpbmt=off" \
        "cpu: cpu@0: not usable for the kernel"; do
        if ! grep -qF -- "$expected" "$log"; then
            echo "error: the kernel does not take the CPU for a U74: $expected" >&2
            exit 1
        fi
    done
fi
reject_failed_tests "$log"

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

if ! grep -qE '^selftest: placement online=4 small_cpus=4 high_cpus=4 min_capacity=[1-9][0-9]* max_capacity=[1-9][0-9]* placed_small=true promoted=false returned=true pass=true$' "$log"; then
    echo "error: placement selftest did not report small-CPU placement" >&2
    exit 1
fi

if ! grep -qE 'selftest: user memory free_before=[1-9][0-9]* free_after=[1-9][0-9]* objects_before=[1-9][0-9]* objects_after=[1-9][0-9]* pass=true' "$log"; then
    echo "error: userspace frame accounting did not report full restoration" >&2
    exit 1
fi

check_disks

if grep -qF "SELFTEST FAIL" "$log"; then
    echo "error: selftest reported failure" >&2
    exit 1
fi

echo "selftest $arch passed"
