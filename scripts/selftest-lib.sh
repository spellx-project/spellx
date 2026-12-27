# SPDX-License-Identifier: GPL-2.0-only
# shellcheck shell=bash

# What the scripts that run the selftest in QEMU have in common. They source this file
# with `repo_root` set.

for tool in sfdisk mkfs.erofs veritysetup; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "error: $tool not found" >&2
        exit 1
    fi
done

# make_disks <name> <initramfs>
#
# Makes three disks for the storage tests and puts what QEMU needs for them into `disk_args`.
# The first two hold a copy of the initramfs, once in a partition and once as a file, which the
# kernel compares with the one in memory. The files are compressed on the first disk and
# have a hash tree behind them, whose root goes to the kernel on the command line. The last
# partition of this disk is for the power cut test. The second disk is read-only, and its
# first partition table is damaged. The third one has two sectors that QEMU never reads or
# writes: one is in the middle of a large file, the other in a partition without files.
make_disks() {
    local name="$1" initrd="$2" files number locked broken blocks root
    disk="$repo_root/target/$name.img"
    locked="$repo_root/target/$name-locked.img"
    broken="$repo_root/target/$name-broken.img"
    writes="$repo_root/target/$name-writes.log"
    rm -f "$disk" "$locked" "$broken" "$writes"
    truncate -s 20M "$disk"
    truncate -s 16M "$locked" "$broken"
    : >"$writes"
    files="$(mktemp -d)"
    mkdir -p "$files/tree/numbers" "$files/tree/programs"
    cp "$initrd" "$files/tree/initramfs.cpio"
    for number in {1..300}; do
        echo "$number" >"$files/tree/numbers/$number"
    done
    (cd "$files/tree/programs" && cpio --quiet --extract child <"$initrd")
    ln -s numbers "$files/tree/link"
    mkfifo "$files/tree/pipe"
    mkfs.erofs --quiet "$files/plain" "$files/tree"
    mkfs.erofs --quiet -zlz4hc -C65536 "$files/lz4" "$files/tree"
    truncate -s %4096 "$files/lz4"
    blocks=$(($(stat -c %s "$files/lz4") / 4096))
    root="$(veritysetup format "$files/lz4" "$files/lz4" --data-blocks "$blocks" \
        --hash-offset "$((blocks * 4096))" | sed -n 's/^Root hash:[[:space:]]*//p')"
    printf '%s\n' 'label: gpt' \
        'start=2048, size=16384, name="selftest-read"' \
        'start=18432, size=8192, name="selftest-write"' \
        'start=26624, size=8000, name="selftest-lz4"' \
        'start=34816, size=4096, name="selftest-journal"' | sfdisk --quiet "$disk"
    printf '%s\n' 'label: gpt' 'start=2048, size=16384, name="selftest-locked"' \
        'start=18432, size=14000, name="selftest-files"' |
        sfdisk --quiet "$locked"
    printf '%s\n' 'label: gpt' 'start=2048, size=14000, name="selftest-broken"' \
        'start=18432, size=2048, name="selftest-unwritable"' | sfdisk --quiet "$broken"
    dd if="$files/plain" of="$broken" bs=512 seek=2048 conv=notrunc status=none
    dd if="$initrd" of="$disk" bs=1M seek=1 conv=notrunc status=none
    dd if="$initrd" of="$locked" bs=1M seek=1 conv=notrunc status=none
    dd if="$files/lz4" of="$disk" bs=512 seek=26624 conv=notrunc status=none
    dd if="$files/plain" of="$locked" bs=512 seek=18432 conv=notrunc status=none
    dd if=/dev/zero of="$locked" bs=512 seek=1 count=1 conv=notrunc status=none
    rm -rf "$files"
    disk_args=(
        -append "selftest.root=$root,$blocks"
        -global virtio-mmio.force-legacy=false
        -blockdev "driver=file,filename=$disk,node-name=disk-file,cache.no-flush=on"
        -blockdev "driver=file,filename=$writes,node-name=writes,cache.no-flush=on"
        -blockdev driver=blklogwrites,file=disk-file,log=writes,node-name=disk
        -device virtio-blk-device,drive=disk
        -drive "if=none,id=locked,format=raw,readonly=on,file=$locked"
        -device virtio-blk-device,drive=locked
        -blockdev "driver=file,filename=$broken,node-name=broken-file,cache.no-flush=on"
        -blockdev "driver=blkdebug,image=broken-file,node-name=broken,$(broken_sector 0 read 5000),$(broken_sector 1 write 18532)"
        -device virtio-blk-device,drive=broken,request-merging=off
    )
}

# QEMU puts requests for neighbouring sectors together and would let all of them fail, so this
# is off for the broken disk.
#
# broken_sector <number> <read|write> <sector>
broken_sector() {
    echo "inject-error.$1.event=none,inject-error.$1.iotype=$2,inject-error.$1.sector=$3,inject-error.$1.errno=5"
}

# check_disks
#
# Looks at what the last run left on the disk from `make_disks`.
check_disks() {
    # What the kernel wrote has to be on the disk and not only in its own memory.
    if [[ "$(dd if="$disk" bs=512 skip=18432 count=1 status=none | head -c 18)" != "written by SpellX" ]]; then
        echo "error: the disk does not contain what the selftest wrote" >&2
        exit 1
    fi

    # QEMU has logged every write and flush. No power cut may cost a program what it had flushed.
    cargo run --quiet --manifest-path "$repo_root/Cargo.toml" --package storage \
        --example power_cuts -- "$writes" 34816 4096
}

# run_until_verdict <log> <command>...
#
# Runs QEMU with its serial port in <log>, sends the key that the console test waits for
# and stops QEMU as soon as the verdict is printed. The timeout only catches hangs.
run_until_verdict() {
    local log="$1" stdin qemu_pid key_sent=0 status=0
    shift
    : >"$log"
    stdin="$(mktemp -u)"
    mkfifo "$stdin"
    exec 3<>"$stdin"
    rm -f "$stdin"
    timeout "${QEMU_TIMEOUT:-60}" "$@" >"$log" 2>&1 <&3 &
    qemu_pid=$!
    # A key sent before the driver has set up the UART would be lost.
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
    exec 3>&-

    # Lines end like on a terminal.
    sed -i 's/\r$//' "$log"
    cat "$log"
    if [[ "$status" -ne 0 && "$status" -ne 124 && "$status" -ne 143 ]]; then
        echo "error: qemu exited with unexpected status $status" >&2
        exit 1
    fi
}

# A test that is not part of the verdict must not fail unnoticed. The timer test runs up to
# three times and counts if one run passes.
reject_failed_tests() {
    local log="$1"
    if grep -a '^selftest: .*pass=false' "$log" | grep -av '^selftest: timer interval ' >&2; then
        echo "error: the tests above have failed" >&2
        return 1
    fi
}
