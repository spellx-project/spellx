#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only

set -euo pipefail

repo_root="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"

qemu_bin="qemu-system-aarch64"
if ! command -v "$qemu_bin" >/dev/null 2>&1; then
    echo "error: $qemu_bin not found" >&2
    exit 1
fi
if ! command -v dtc >/dev/null 2>&1; then
    echo "error: dtc not found" >&2
    exit 1
fi
if ! command -v python3 >/dev/null 2>&1; then
    echo "error: python3 not found" >&2
    exit 1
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

cargo --config "$repo_root/.cargo/config.toml" build --manifest-path "$repo_root/Cargo.toml" \
    --package spellx-kernel --target aarch64-unknown-none --bin spellx \
    --features spellx-kernel/qemu-virt-aarch64,spellx-kernel/selftest,spellx-kernel/selftest-light-load

kernel="$repo_root/target/aarch64-unknown-none/debug/spellx"
initrd="$repo_root/target/aarch64-unknown-none/debug/initramfs.cpio"
raw="$repo_root/target/qemu-a30s-topology.bin"
dtb="$repo_root/target/qemu-a30s-topology.dtb"
dts="$repo_root/target/qemu-a30s-topology.dts"
log="$repo_root/target/qemu-a30s-topology.log"
mkdir -p "$repo_root/target"

"$objcopy_bin" -O binary "$kernel" "$raw"
"$qemu_bin" -machine virt,gic-version=3,dumpdtb="$dtb" -cpu cortex-a53 -m 128M \
    -smp 8,clusters=2,cores=4,threads=1 -display none -monitor none >/dev/null 2>&1
dtc -I dtb -O dts -o "$dts" "$dtb" 2>/dev/null
python3 - "$dts" <<'PY'
import re
import sys
from pathlib import Path
path = Path(sys.argv[1])
text = path.read_text()
for node in ("6", "7"):
    pattern = r'(cpu@%s\s*\{.*?compatible\s*=\s*")([^"]+)(";)' % node
    text, count = re.subn(pattern, r'\1arm,cortex-a73\3', text, count=1, flags=re.S)
    if count != 1:
        raise SystemExit(f"error: could not patch cpu@{node} compatible")
path.write_text(text)
PY
dtc -I dts -O dtb -o "$dtb" "$dts" 2>/dev/null

echo "$("$qemu_bin" --version | sed -n '1p')"

status=0
set +e
( sleep 1; printf 'Z'; sleep "${QEMU_TIMEOUT:-90}" ) | timeout "${QEMU_TIMEOUT:-90}" "$qemu_bin" \
    -machine virt,gic-version=3 \
    -cpu cortex-a53 \
    -m 128M \
    -smp 8,clusters=2,cores=4,threads=1 \
    -dtb "$dtb" \
    -display none \
    -monitor none \
    -serial stdio \
    -device loader,file="$initrd",addr=0x42000000,force-raw=on \
    -kernel "$raw" >"$log" 2>&1
status=$?
set -e

cat "$log"

if [[ "$status" -ne 0 && "$status" -ne 124 ]]; then
    echo "error: qemu exited with unexpected status $status" >&2
    exit 1
fi

for expected in \
    "SpellX" \
    "cpu: count=8 boot=0 clusters=2 capacity_property=0" \
    "cpu: id=0 hardware_id=0x0 cluster=0 kind=CortexA53 capacity=400 source=compatible" \
    "cpu: id=5 hardware_id=0x5 cluster=1 kind=CortexA53 capacity=400 source=compatible" \
    "cpu: id=6 hardware_id=0x6 cluster=1 kind=CortexA73 capacity=1000 source=compatible" \
    "cpu: id=7 hardware_id=0x7 cluster=1 kind=CortexA73 capacity=1000 source=compatible" \
    "selftest: smp cpus=8 online=8 started=7 already_online=0 failed=0 pass=true" \
    "selftest: placement online=8 small_cpus=6 high_cpus=2 min_capacity=400 max_capacity=1000 placed_small=true promoted=true pass=true" \
    "selftest: timer interval ticks=300 observed=300" \
    "selftest: timer interval busy_cpus=1 ticks=300 observed=300" \
    "selftest: user selftests pass=true" \
    "selftest: user preemption pass=true" \
    "SELFTEST PASS"; do
    if ! grep -qF -- "$expected" "$log"; then
        echo "error: expected eight-core selftest output not found: $expected" >&2
        exit 1
    fi
done

ipi_lines="$(grep -cE '^selftest: ipi target=[0-9]+ latency_ticks=[0-9]+ latency_us=[0-9]+ pass=true$' "$log" || true)"
if [[ "$ipi_lines" -ne 7 ]]; then
    echo "error: expected seven passing IPI latency lines, found $ipi_lines" >&2
    exit 1
fi

if ! grep -qE 'selftest: timer interval ticks=300 observed=300 period_ticks=[1-9][0-9]* min_ticks=[0-9]+ max_ticks=[0-9]+ mean_ticks=[0-9]+ stddev_ticks=[0-9]+ spread_ticks=[0-9]+ late_count=[0-9]+ off_count=[0-9]+ missing=false pass=true' "$log"; then
    echo "error: eight-core timer interval selftest did not pass" >&2
    exit 1
fi

if ! grep -qE 'selftest: timer interval busy_cpus=1 ticks=300 observed=300 period_ticks=[1-9][0-9]* min_ticks=[0-9]+ max_ticks=[0-9]+ mean_ticks=[0-9]+ stddev_ticks=[0-9]+ spread_ticks=[0-9]+ late_count=[0-9]+ off_count=[0-9]+ missing=false pass=true' "$log"; then
    echo "error: eight-core busy timer interval selftest did not pass" >&2
    exit 1
fi

if ! grep -qE '^selftest: scheduler preemptions=[1-9][0-9]* promotions=[1-9][0-9]* migrations=[1-9][0-9]* small_placements=[1-9][0-9]* tickless_idle=[1-9][0-9]* pass=true$' "$log"; then
    echo "error: eight-core scheduler selftest did not report promotion and migration" >&2
    exit 1
fi

if grep -qF "SELFTEST FAIL" "$log"; then
    echo "error: eight-core selftest reported failure" >&2
    exit 1
fi

echo "a30s topology qemu selftest passed"
