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
relocated_dir="$repo_root/target/qemu-aarch64-relocated"
relocated="$relocated_dir/spellx"
log="$repo_root/target/qemu-aarch64-relocated.log"
mkdir -p "$relocated_dir"

python3 - "$kernel" "$relocated" 0x02000000 <<'PY'
import struct
import sys

source, destination, delta_text = sys.argv[1:4]
delta = int(delta_text, 0)
ram_start = 0x40000000
ram_end = 0x48000000
ramoops_start = 0x44000000
ramoops_end = 0x44010000

with open(source, "rb") as handle:
    image = bytearray(handle.read())

if len(image) < 64 or image[:4] != b"\x7fELF":
    raise SystemExit("error: kernel is not an ELF file")
if image[4] != 2 or image[5] != 1:
    raise SystemExit("error: kernel is not a little-endian ELF64 file")

entry = struct.unpack_from("<Q", image, 0x18)[0]
phoff = struct.unpack_from("<Q", image, 0x20)[0]
phentsize = struct.unpack_from("<H", image, 0x36)[0]
phnum = struct.unpack_from("<H", image, 0x38)[0]
if phentsize < 56 or phoff + phentsize * phnum > len(image):
    raise SystemExit("error: invalid ELF program header table")

struct.pack_into("<Q", image, 0x18, entry + delta)

load_count = 0
for index in range(phnum):
    offset = phoff + index * phentsize
    p_type = struct.unpack_from("<I", image, offset)[0]
    if p_type != 1:
        continue
    p_paddr = struct.unpack_from("<Q", image, offset + 24)[0]
    p_memsz = struct.unpack_from("<Q", image, offset + 40)[0]
    relocated_base = p_paddr + delta
    relocated_end = relocated_base + p_memsz
    if relocated_base < ram_start or relocated_end > ram_end:
        raise SystemExit("error: relocated segment falls outside QEMU RAM")
    if relocated_base < ramoops_end and relocated_end > ramoops_start:
        raise SystemExit("error: relocated segment overlaps the QEMU ramoops region")
    struct.pack_into("<Q", image, offset + 24, relocated_base)
    load_count += 1

if load_count == 0:
    raise SystemExit("error: kernel ELF has no PT_LOAD segments")

with open(destination, "wb") as handle:
    handle.write(image)
PY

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
    -kernel "$relocated" >"$log" 2>&1 || status=$?

cat "$log"

if [[ "$status" -ne 0 && "$status" -ne 124 ]]; then
    echo "error: qemu exited with unexpected status $status" >&2
    exit 1
fi

for expected in \
    "SpellX" \
    "psci:" \
    "boot: mode=EL1" \
    "memory: total=" \
    "protections: wxn=" \
    "smp: cpus=4 online=4 started=3 already_online=0 failed=0"; do
    if ! grep -qF -- "$expected" "$log"; then
        echo "error: expected boot output not found: $expected" >&2
        exit 1
    fi
done
