<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Testing

Everything here runs on a computer without a board, and CI runs all of it for every push.

| You have changed | Run |
|---|---|
| anything | `scripts/check.sh` |
| the kernel, the framework or a program | also the [selftest](#the-selftest) for both architectures |
| the shell, the display or the keys | also `scripts/run-qemu-console.sh` |
| the scheduler, interrupts or the number of CPUs | also `scripts/run-qemu-a30s-topology.sh` |

You need rustup and `dtc` for the first line, and QEMU, `cpio`, `sfdisk`, `mkfs.erofs` and
`veritysetup` for the others. On
Debian and Ubuntu, these are the packages `device-tree-compiler`, `qemu-system-arm`,
`qemu-system-misc`, `cpio`, `fdisk`, `erofs-utils` and `cryptsetup-bin`.

## Without QEMU

`scripts/check.sh` stops at the first error. It checks the format, runs all tests that need no kernel,
runs clippy for the computer and for every board, and calls four scripts for rules that the compiler
does not know:

| Script | Rule |
|---|---|
| `scripts/check-unsafe.sh` | `unsafe` only in the directories of `ci/unsafe-allowlist` |
| `scripts/check-quirks.sh` | every quirk names a test that exists |
| `scripts/check-idl.sh` | the generated interface code matches `idl/` |
| `scripts/check-wording.sh` | no notes from planning and no paths of your computer in the files |

The tests also read the documentation, in `framework/tests/docs.rs`. The numbers in [System
calls](system-calls.md) and [Rings](rings.md) must be those of the code, and nothing may be missing
there. Links and the names of files must lead somewhere, and the code in [Writing a
program](writing-a-program.md) must exist.

The readers of foreign data get many inputs with random damage: devicetrees, cpio archives,
partition tables, compressed data and file system images. They may refuse an input, but must not panic or
hand out anything that lies outside of it. The numbers are the same in every run, so a failure repeats. The
selftest does the same with ELF files, because their reader needs the memory of the kernel.

Without `mkfs.erofs`, the tests of the file system pass without checking anything.

## In QEMU

Each script builds a kernel, starts it, checks what it prints and fails if something is missing.
`<arch>` is `aarch64` or `riscv64`.

| Script | What it shows |
|---|---|
| `scripts/run-qemu-aarch64.sh`, `scripts/run-qemu-riscv64.sh` | the kernel boots with four CPUs |
| `scripts/run-qemu-aarch64-relocated.sh` | it boots at another address than the one it was linked for |
| `scripts/run-qemu-selftest.sh` `<arch>` | the tests inside the kernel |
| `scripts/run-qemu-selftest-wx.sh` `<arch>` | writes to kernel code, a page table and a constant are faults, and the report names the calls |
| `scripts/run-qemu-console.sh` `<arch>` | `/init` starts the console shell, and it reacts to keys |
| `scripts/run-qemu-terminal.sh` `<arch> --test` | commands typed into the serial port and their answers. Without `--test`, you type |
| `scripts/run-qemu-a30s-topology.sh` | the selftest with the CPUs and the interrupt controller of the Galaxy A30s |
| `scripts/run-qemu-probe.sh` | the image that reports how a phone has started it |

These variables change a run:

| Variable | Effect |
|---|---|
| `QEMU_TIMEOUT` | seconds until a run counts as stuck |
| `SELFTEST_LIGHT_LOAD=1` | keeps only one CPU busy during the timer test. Use it on a busy computer, as CI does |
| `SELFTEST_PROFILE=release` | an optimised kernel |
| `SELFTEST_CPU=cortex-a76` | another CPU of QEMU. `max` has every feature, also the random instruction |
| `SELFTEST_CPU=u74` | RISC-V with the extensions of the VisionFive 2: no Sstc, no Svpbmt, and a first CPU that no kernel can use |
| `SELFTEST_GIC=2` | the interrupt controller of the Galaxy A30s in place of a GICv3 |
| `SELFTEST_MEMORY=6G` | more memory than the usual 256 MiB |
| `SELFTEST_NO_AFFINITY_INFO=1` | test builds answer `NOT_SUPPORTED` to PSCI `AFFINITY_INFO`, as PSCI 0.1 firmware does |
| `SELFTEST_ALREADY_ON_FOREVER=1` | together with the one above, test builds make the first three `CPU_ON` calls answer `ALREADY_ON`; with this variable every call does, so switching a CPU on times out |

## The selftest

The feature `selftest` adds tests to the kernel that need a running machine: the start of all CPUs,
interrupts, timers, stacks, memory for devices, kernel tasks and the scheduler. Programs use every
system call, crash, take all memory and call the kernel with random arguments. Groups of programs do
random things to each other and are ended in the middle of it, and threads of one program close each other's
handles. Afterwards the kernel must have as
many objects as before.

The script gives the kernel three disk images. The kernel and programs read and write them from all CPUs,
open files and directories in the file systems on them and start programs from there. One image has a
hash tree. The kernel changes a bit of it on the disk and has to notice.

Each test prints one line, and the last line is the verdict:

```text
selftest: channel ping across cpus pass=true
SELFTEST PASS
```

**Finding a failure.** Search for `pass=false`. If the output just stops, the test after the last line
hangs. Some lines carry a `code`: search for `check(<code>` in
`framework/userspace/child/src/main.rs`.

**Failures that are none.** The timer test compares 300 interrupts with the clock. It fails when QEMU
does not get its share of the computer, and so it runs up to three times. Do not run other heavy work
next to the selftest.

The same tests run on a phone, see [Galaxy A30s](devices/galaxy-a30s.md).

### Locks

Builds with debug assertions remember which locks were taken while another was held, and which ones
interrupt handlers use. When two orders contradict each other, they panic with `locks can deadlock`
and name the places where the locks were made, even if no CPU had to wait. All locks that are made at
the same place count as one kind, so two of the same kind must not be held at once.

The line `selftest: lock order` says how many kinds and orders the run has seen. Only code that ran is
checked, so a new path needs a test.

### Power cuts

A disk may lose what nobody has flushed. To test this, a program on every CPU writes numbered records:
the data, a flush, the number, another flush. QEMU logs every write and every flush. After the run,
`storage/examples/power_cuts.rs` goes through this log. For each moment, it builds eight disks that a
power cut could have left behind, with some of the writes since the last flush and without the others.
On each of them, the record with the last number has to be complete.

### Failures on demand

Nothing may go wrong for the kernel because something else has.

**No memory.** A program uses everything once: channels, rings, groups, files and other programs. It runs
again and again, and each time another place in the kernel gets no memory, about 80 of them. The program
must get `ERR_NO_MEMORY` and succeed when it tries again. Afterwards the kernel must have exactly as many
objects and as much free memory as before, so this finds leaks too. The places are those that ask
`faults::strikes` in the framework.

**A broken disk.** QEMU never reads one sector of the third disk and never writes another. Only operations
that need these sectors may fail, and only the file that contains one is damaged.

### Latency

Lines that start with `latency:` are measurements and cannot fail. Compare only optimised kernels on
the same computer. QEMU translates code and has no real caches, so its numbers say nothing about a
phone.

| Value | Meaning |
|---|---|
| `process_us` | starting a program that gives the CPU away five times and exits |
| `syscall_ns` | the shortest system call |
| `message_ns` | sending a message to a program that waits for it on the same CPU |
| `message_other_cpu_ns` | the same between two CPUs |
| `wake_ns` | from waking an urgent task to its first instruction, on a CPU that sleeps |
| `wake_busy_ns` | the same on a CPU that runs a normal task |
| `timer_late_ns` | how late a sleep of one millisecond ends |
| `heap_ns` | allocating a small object and freeing it again |
| `heap_all_cpus_ns` | the same while every CPU does it |
| `lock_turns` | how often a CPU got a lock that all want for 20 ms, the fewest and the most of all CPUs |
| `lock_wait_us` | the longest that one of them waited for it |
| `disk_read_us` | reading 4 KiB from a disk, the median |
| `disk_mb_per_s` | reading a partition in requests of 1 MiB |
| `sha256_mb_per_s` | hashing blocks of 4 KiB. `in_hardware` says whether the CPU has instructions for it |
| `random_ns` | making 32 random bytes, without the system call |
| `file_mb_per_s` | reading a file: from an image without compression, from one with it, and from that one with a hash tree |

`wake_ns`, `wake_busy_ns` and `timer_late_ns` show the median and the worst of 101 samples.

## Writing a test

- Logic without hardware gets a test next to the code. For drivers, `framework::testing` has registers,
  interrupts and DMA memory that a test controls.
- Behaviour that needs a CPU, page tables or a program belongs in the selftest. Print a line that ends
  with `pass=true` or `pass=false`, and count the result in the verdict.
- A fixed error gets a test that fails without the fix.
