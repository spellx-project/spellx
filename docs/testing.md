<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Testing

Everything here runs on a computer without a board. CI runs all of it for every push.

## Before a commit

```sh
cargo fmt --all --check
cargo test --workspace --exclude spellx-kernel
cargo clippy --workspace --all-targets --exclude spellx-kernel --features framework/test-support
cargo clippy --workspace --lib --bins --exclude bootimg --exclude idl --target aarch64-unknown-none --features spellx-kernel/qemu-virt-aarch64
cargo clippy --workspace --lib --bins --exclude bootimg --exclude idl --target aarch64-unknown-none --features spellx-kernel/galaxy-a30s
cargo clippy --workspace --lib --bins --exclude bootimg --exclude idl --target riscv64gc-unknown-none-elf --features spellx-kernel/qemu-virt-riscv64
```

The tests of the file system make their images with `mkfs.erofs` from `erofs-utils`. Without
it, they pass without a check.

`framework/tests/docs.rs` compares the documentation with the code. Every number in the tables
of [handles.md](handles.md) has to be that of `framework/src/user_abi.rs`, and no system call,
right, limit or error may be missing. Links and the names of files have to lead somewhere.

Four scripts check rules that the compiler does not know:

| Script | Rule |
|---|---|
| `scripts/check-unsafe.sh` | `unsafe` only in the directories of `ci/unsafe-allowlist` |
| `scripts/check-quirks.sh` | every quirk names a test that exists |
| `scripts/check-idl.sh` | the generated interface code matches `idl/` |
| `scripts/check-wording.sh` | no internal planning words in the history and the files |

## In QEMU

You need `qemu-system-aarch64`, `qemu-system-riscv64`, `dtc`, `sfdisk` and
`mkfs.erofs`. Each script builds the
kernel, starts it, checks what it prints and returns an error if a line is missing.

| Script | What it shows |
|---|---|
| `run-qemu-aarch64.sh`, `run-qemu-riscv64.sh` | the kernel boots with four CPUs |
| `run-qemu-aarch64-relocated.sh` | it boots at another address than the linked one |
| `run-qemu-selftest.sh <arch>` | the tests inside the kernel, see below |
| `run-qemu-selftest-wx.sh <arch>` | a write to kernel code is a reported fault, with the calls that led to it |
| `run-qemu-console.sh <arch>` | `/init` starts the console shell, and it reacts to keys |
| `run-qemu-a30s-topology.sh` | the selftest and its disks with a GICv2, six small and two large CPUs |
| `run-qemu-probe.sh` | the boot probe image and its restart |

`<arch>` is `aarch64` or `riscv64`.

| Variable | Effect |
|---|---|
| `QEMU_TIMEOUT` | seconds before a run counts as stuck |
| `SELFTEST_LIGHT_LOAD=1` | keeps only one CPU busy during the timer test |
| `SELFTEST_CPU` | another CPU model of QEMU, for example `cortex-a76` |
| `SELFTEST_PROFILE=release` | an optimised kernel |
| `SELFTEST_GIC=2` | the interrupt controller of the Galaxy A30s in place of a GICv3 |
| `SELFTEST_MEMORY=6G` | the memory of the machine, 256 MiB without it |

## The selftest

The feature `selftest` adds tests to the kernel that need a running machine: CPU start,
interrupts, timers, stacks, memory for devices, kernel tasks, the scheduler, and programs
that use every system call, crash, take all memory or call the kernel with random
arguments. Groups of programs also do random things to each other and are ended in the
middle of it, after which the kernel must have as many objects as before. Each test prints one line, and the last line is the verdict:

```
selftest: channel ping across cpus pass=true
SELFTEST PASS
```

The script gives the kernel two disk images. The kernel and programs read and write them
from all CPUs. The kernel also reads the files in two file systems and starts a program from
there. The script then checks that what the kernel wrote is in the image.

Search the output for `pass=false` to find what failed. If the output just stops, the test
after the last line hangs. The same image runs on a phone, see
[Galaxy A30s](devices/galaxy-a30s.md).

The timer test compares 300 interrupts with the clock. It fails when the computer is so
busy that QEMU does not get its share, and so it runs up to three times.

### Locks

Builds with debug assertions remember which locks were taken while another was held, and
which ones interrupt handlers use. They panic with `locks can deadlock` when two orders
contradict each other, even if no CPU had to wait. The panic names the places where the
locks were made. A lock counts together with all others made at the same place, so two of
them must not be held at once. The line `selftest: lock order` says how many kinds of locks
and orders the run has seen. Only code that ran is checked, so a new path needs a test.

### Power cuts

A disk may lose what nobody has flushed. To test this, a program on every CPU writes
numbered records: the data, a flush, the number, another flush. QEMU logs every write and
every flush. After the run, `storage/examples/power_cuts.rs` goes through this log. For each
moment it builds eight disks that a power cut could have left behind, with some of the
writes that came after the last flush and without the others. On each of them, the record
with the last number has to be complete.

### Latency

The lines that start with `latency:` are measurements, not tests:

| Value | Meaning |
|---|---|
| `process_us` | starting a program, giving the CPU away five times and exiting |
| `syscall_ns` | the shortest system call |
| `message_ns` | sending a message to a program on the same CPU that waits for it |
| `message_other_cpu_ns` | the same between two CPUs |
| `wake_ns` | from waking an urgent task to its first instruction on a sleeping CPU |
| `wake_busy_ns` | the same on a CPU that runs a normal task |
| `timer_late_ns` | how late a sleep of one millisecond ends |
| `heap_ns` | allocating a small object and freeing it again |
| `heap_all_cpus_ns` | the same while every CPU does it |
| `lock_turns` | how often the CPU with the fewest and the one with the most turns got a lock that all want for 20 ms |
| `lock_wait_us` | the longest that one of them waited for it |
| `disk_read_us` | the median time to read 4 KiB from a disk |
| `disk_mb_per_s` | reading a partition in requests of 1 MiB |
| `file_mb_per_s` | reading a file, once from an image without compression and once with it |

The three values with two numbers are the median and the worst of 101 samples. Compare
only optimised builds from the same computer. QEMU translates code and has no real
caches, so its numbers say nothing about a phone.

## Writing a test

- Logic without hardware belongs in a host test next to the code. `framework::testing` has
  fake registers, interrupts and DMA memory for drivers.
- Behaviour that needs a CPU, a page table or a program belongs in the selftest. Add a line
  that ends with `pass=true` and require it in `scripts/run-qemu-selftest.sh`.
- A fixed error gets a test that fails without the fix.
