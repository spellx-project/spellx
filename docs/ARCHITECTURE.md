<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Architecture

This document explains how the SpellX kernel is built and why. It covers what
exists today and says so where something does not. When it disagrees with the
code, the code is right and this document must be fixed.

Other documents go into detail:

| Document | Content |
|---|---|
| [Handles, channels and user mode](handles.md) | the interface between programs and the kernel |
| [Writing a driver](writing-a-driver.md) | a driver crate from an empty folder to a passing test |
| [Adding a board](adding-a-board.md) | what a new device needs |
| [Testing](testing.md) | every check, what it proves and how to read a failure |
| [Framebuffer console](framebuffer.md) | text and frames on a firmware framebuffer |
| [Galaxy A30s](devices/galaxy-a30s.md) | building, flashing and restoring the phone |
| `drivers/` | one page per driver |
| `rfc/` | decisions that changed an interface |

## The idea

SpellX is a framekernel for AArch64 and RV64. The whole kernel runs in one
address space, like a monolithic kernel, but only one part of it may contain
`unsafe` code:

- `framework/` wraps every hardware and memory primitive in a typed object, such
  as `MmioRegion`, `Irq`, `FrameSpan` or `UserSpace`.
- Everything else, drivers included, is safe Rust with `#![forbid(unsafe_code)]`.
  It can use only the objects it is given at boot or probe time.

A call from a driver to the framework is an ordinary function call, so this costs
no more than a monolithic kernel. The code that has to be trusted for memory
safety stays small enough to review.

`ci/unsafe-allowlist` lists the directories that may use `unsafe`, and
`scripts/check-unsafe.sh` rejects it everywhere else. Every unsafe block says in a
`SAFETY` comment why it is sound.

## Layers

| Directory | Task |
|---|---|
| `framework/` | boot, memory, traps, interrupts, timers, SMP, devicetree, executor, logs, test fakes |
| `framework/userspace/` | the runtime for user programs, `init`, the console shell and a test program |
| `kernel/` | handles, channels, rings, processes, the scheduler, display and input services |
| `class/<class>/` | the trait that every driver of a kind implements |
| `drivers/<class>/<name>/` | one crate per driver |
| `bus/<name>/` | finds the devices of a bus, for example virtio |
| `storage/` | partitions, the EROFS file system and LZ4 |
| `devices/<name>/` | one board: `device.toml` and a devicetree |
| `chips/<name>/` | notes shared by boards with the same chip |
| `idl/` | interface definitions and their generator |
| `tools/metadata/` | reads and validates `device.toml` and `driver.toml` for the build |
| `tools/bootimg/` | builds and checks Android boot images |

## Boot

The boot code in `framework/src/boot/` is entered at the start of the image, turns
on the MMU with minimal page tables and jumps to the upper half of the address
space. The framework then parses the devicetree, builds the final page tables and
hands a `BootContext` to the kernel.

### AArch64

- The image starts with an arm64 Linux Image header, so Android bootloaders and
  QEMU can load it. The devicetree address arrives in `x0`.
- An entry at EL2 drops to EL1. The kernel never runs at EL2.
- The image may be loaded anywhere. The code finds its physical base relative to
  the program counter, and every later mapping is derived from it.
  `kernel_load_address` in `device.toml` is only the value written into the boot
  image.
- The early tables map the linked kernel range with 4 KiB pages and cover at most
  32 MiB. The linker checks this limit.

### RISC-V

- OpenSBI starts the kernel in S-mode at `0x80200000`, with the hart id in `a0` and
  the devicetree address in `a1`.
- The early tables map the first 256 GiB at their physical addresses, because the
  devicetree can lie anywhere in RAM, and the gigabyte at `0x80000000` also in the kernel
  window.

### Devicetree

The firmware devicetree is used if the pointer leads to a valid one. It is copied
into kernel memory before use. Otherwise the kernel uses the board devicetree that
`dtc` compiled into it. A board can ask for its own tree first with
`spellx,boot-source = "embedded"` in `/chosen`.

The parser walks the blob in place and allocates nothing. RFC 0003 has the
details.

## Memory

### Physical memory

The frame allocator manages frames of 4 KiB in at most 32 regions of RAM. It keeps two
bits for each frame, in a table that it puts into the lowest free place of the RAM. It
never hands out the kernel image, the devicetree, the initramfs, ramoops or any
`reserved-memory` region. Frames are zeroed before they are handed out. `Frame`,
`FrameRange` and `FrameSpan` own their memory and give it back when they are dropped.

The kernel heap sits on top. Objects of up to 1024 bytes share pages in seven size
classes, and larger ones take whole frames. Each CPU keeps up to 32 freed objects of
every class, at most a page of memory per class, and reuses them without a lock that
other CPUs want. A page goes back with its last object. An allocation that finds no
memory first collects what the CPUs keep. When there is still none left for the kernel
itself, it writes a panic record and stops. Programs are refused before that: the last 4
MiB belong to the kernel, see [Handles](handles.md).

### Address space

Both architectures use 4 KiB pages. The kernel lives in the upper half, programs in
the lower half.

| | AArch64 | RISC-V |
|---|---|---|
| Translation | 4 levels, 48 bits | Sv39 |
| Kernel | linked base + `0xffff800000000000` | `0xffffffc080200000` |
| Direct map of RAM | `0xffff880000000000`, 8 TiB | `0xffffffc800000000`, 128 GiB |
| Device window | `0xffff900000000000`, 16 TiB | `0xffffffe800000000`, 64 GiB |
| Stacks and uncached memory | `0xffffa00000000000` | `0xfffffff800000000` |

A physical address appears in the direct map and in the device window at the start of the
area plus the address. RAM and registers that lie further away are reported and not used.

The direct map is readable and writable but never executable. It consists of blocks of 1
GiB and 2 MiB where these fit, which saves page tables and entries in the TLB. Device
registers are mapped only in the device window: as `Device-nGnRE` on AArch64, and with
the I/O type of Svpbmt on RISC-V when the CPU has it. The kernel base is not randomised.

### Protection

- No mapping is writable and executable. `Mapping` has no such variant, so it cannot
  be written down in code.
- Kernel text is read-only, and everything that is not text is non-executable.
- On AArch64 every CPU sets `SCTLR_EL1.WXN`. With `FEAT_PAN`, taking an exception
  also blocks kernel access to user addresses. CPUs without it, such as the
  Cortex-A53 and Cortex-A73, run with `pan=off`.
- On RISC-V `sstatus.SUM` and `sstatus.MXR` stay clear.
- Programs cannot mask interrupts and cannot read or program the timers and the
  performance counters. Every CPU closes these registers when it starts, because their
  value after a reset is undefined.
- The kernel never follows a user pointer. It checks the range against the page
  tables of the process and copies through the direct map.

The boot log reports the result in the line that starts with `protections:`. The
selftest reads the registers back on every CPU after user programs have run.

### Stacks

| Stack | Size |
|---|---|
| kernel stack of the boot CPU | 64 KiB |
| kernel stack of every other CPU | 32 KiB |
| exception stack of every CPU | 64 KiB |
| stack of a kernel thread | 64 KiB |

The page below each stack is unmapped, so an overflow is a fault and not silent damage.
Traps, interrupts and system calls run on the exception stack. The deepest path is the
creation of a process.

### Memory for devices

A driver that uses DMA gets an allocator with its resources. Three types keep the memory
of a device apart from the rest of the kernel:

- A `DmaBuffer` carries data. The CPU owns it and can read and write it, or the device
  owns it and only its address is available. The change between the two does the cache
  maintenance, if the device does not see the data cache.
- A `ProgramBuffer` is a part of a memory object. The device fills or reads it without a
  copy. The kernel gets no reference to its contents, because programs may change them at
  any time.
- A `SharedArea` holds descriptor rings that both sides use at the same time. It is
  accessed one value at a time and is mapped uncached for such a device.

`dma-coherent` and `dma-noncoherent` in the devicetree say which kind a device is.
Without them, a RISC-V device is coherent and an AArch64 device is not. Only these types
hand out addresses for devices. A register write comes after all earlier writes to
memory, so a device that is told about a descriptor also sees it.

A driver can still give its device a wrong length. Only an IOMMU could prevent that, and
no supported board has a driver for one.

## Traps and faults

Each CPU finds its own data through `TPIDR_EL1` on AArch64 and through `sscratch` on
RISC-V. A program can change neither. Its own thread pointer, `TPIDR_EL0` or `tp`, is
part of its saved registers.

The trap entry saves the integer registers on the exception stack, and the
floating-point registers as well: always on AArch64, where the compiler uses them in
the kernel too, and only for traps from user mode on RISC-V.

A fault in a program ends that program and prints one line. A fault in the kernel, even
inside a trap, stops the kernel after a report with the registers and the calls that led
there. A panic prints the same calls:

```
fault: data abort (translation) at 0x0000000000000010 pc=0xffff80004005ace4 mode=EL1
backtrace:
  0xffff80004005ace4 memcpy+0xd8
  0xffff800040019490 spellx::userland::syscall_channel_read+0x38
  0xffff800040011fb8 spellx::userland::dispatch_syscall+0x2d4
  0xffff8000400146a4 spellx::userland::user_trap_handler+0x218
  0xffff8000400521e8 spellx_exception_entry+0xd0
  program at 0x00000000000119ec
```

The calls come from the frame pointers on the stack, and the kernel only follows those that
lead to a mapped stack. After an interrupt, the line `interrupted:` comes before the code that
it interrupted. A function that the compiler has merged into its caller does not show. With
the kernel file of the same build, `llvm-addr2line -fipCe <kernel> <address>` finds it and the
line of the source.

`scripts/kernel-linker.sh` links the kernel twice and gives the second result a list of all
functions in the first one, about 70 KiB. A fault on the exception stack uses the rest of that
stack, so that the calls before it stay intact. A fault during the report gets one line.

Panics and kernel faults go to the console and to ramoops in the format of the
Linux pstore, so another system can read them after a reset. The ramoops region
comes from the firmware devicetree, or from `device.toml` if that has none.

## Interrupts

An interrupt controller driver implements `IrqController` and is installed by the
generated board code. Other drivers only see `Irq`: `wait` enables the line and
completes when the interrupt arrives.

On an interrupt, the framework claims it, disables the line, wakes the waiting task
and completes the interrupt. The controller lock is held only for the claim and for
the completion, never while other code runs. The timer and interrupts between CPUs
are handled directly.

Drivers say after each interrupt whether their device had a reason for it. A line that
interrupts a hundred times in a row without one goes into the kernel log and is then
enabled at most every 100 ms, so a broken device cannot take a CPU away from the rest.

CPUs signal each other with interrupt 0 of the GIC or through SBI. Each CPU asks a GICv2
for its own target bit when it starts, because the devicetree does not contain them.

## Time

Each CPU has its own timer state and programs only its next deadline: the earliest
sleep or the end of the current time slice. Without a deadline the timer is off, and
an idle CPU sleeps until something happens. There is no periodic tick.

AArch64 uses the physical timer of EL1. RISC-V uses `stimecmp` if the CPU has Sstc,
and SBI otherwise.

`Timer::sleep` returns a future. The sleeping futures of a CPU form a list, sorted by
deadline, that links the futures themselves. Any number can wait without taking memory,
and the interrupt looks only at the front.

Programs read the clock and wait for deadlines with system calls or in a ring (RFC 0007).
Every CPU sorts the deadlines that were set on it, and an urgent task serves them. It uses
one sleep, no matter how many programs wait. A program can allow the kernel to be late by
some time, so that deadlines close together share an interrupt.

## Asynchronous work

Driver methods return futures. There are two ways to run one:

- `executor::block_on` runs it on the current CPU and lets the CPU sleep while it waits.
  Boot code and the console use this.
- `task::spawn` makes it a task of a CPU, and the caller goes on.

Tasks run in kernel threads. Every CPU has two, and each runs up to 64 tasks:

| Thread | Work | Gives up the CPU |
|---|---|---|
| urgent | short work that others wait for, such as the end of a device request | when no task can go on |
| normal | everything else | after a time slice, or for an urgent task |

An interrupt that wakes an urgent task takes the CPU from a program or from the normal
thread. The normal thread and programs take turns. A task stays on the CPU it was
started on.

A thread never loses the CPU while it holds a spin lock, because the CPU could then wait
for a lock that only the thread can release. Each CPU counts the locks it holds, and an
interrupt that finds one asks again shortly after.

Waking a task sets a bit and, for another CPU, sends an interrupt. It needs no memory and
no lock, so an interrupt handler can do it.

Serial drivers fall back to polling when interrupts are masked. Output therefore
works during early boot and in a panic.

## CPUs

The framework reads up to eight CPUs from `/cpus`. The boot CPU becomes number 0,
and the others keep their order. The capacity of a CPU comes from
`capacity-dmips-mhz`, or from a table for known cores: 1000 for Cortex-A73, 400 for
Cortex-A53, 1000 for anything unknown.

`smp::start_all` starts the other CPUs one after another through PSCI or SBI HSM. A
CPU that does not come up within a second is counted as failed, and the boot goes
on without it.

The kernel keeps the data of each CPU in a `PerCpu` record.

## Scheduling

Each CPU has its own run queue. There is no global queue and no global lock.

- A process gets a time slice and goes back into the queue when it is used up. The next one is
  the one that has had the least of its share, see below.
- A new process starts on the smallest CPU that is not busy. When it uses its full
  slices there, it moves once to a faster CPU.
- A woken process returns to the CPU it ran on last. That CPU is interrupted only if
  it is idle.
- When a process has used up its slice and others wait on its CPU, it continues on a CPU that
  has nothing to do. A woken process does the same if others already wait where it ran last.
  A process that computes much prefers a faster CPU, also when nobody waits.

Work moves only at these moments, so two programs that take turns with short messages stay on
one CPU, and a CPU without work never wakes up to look for some.

A process that blocks marks itself as blocked and then looks once more for what it
waits for. The other side stores its data first and looks for waiters afterwards. A
full fence on both sides makes sure that at least one of them sees the other, so no
wakeup is lost.

Every channel, event, process and ring has a list of the processes that may wait for it, so
the cost of a wakeup does not depend on how many processes exist. One CPU at a time goes
through such a list. When the object changes again meanwhile, another CPU leaves a note, and
the first one starts over.

### Shares

A CPU divides its time among the groups that stand next to each other, and each group divides
what it gets among the programs and groups inside. Every one of them has a clock that advances
while the CPU works for it, more slowly for a larger share, and the scheduler takes the one that
is furthest behind. A program that has slept is put one time slice behind the others, so it
soon gets the CPU but has saved nothing up. RFC 0010 describes the rules, and
`framework/src/share.rs` contains them.

There are no deadlines for programs and no energy model yet.

## Memory shared between CPUs

**Unmapping.** The CPU that removes a mapping sends an interrupt to all others, and
each drops its cached translations and answers. The memory goes back to the
allocator only when all have answered. A CPU that is late, because it had interrupts
masked for more than a second, does not hold up the caller. The memory then waits
until that CPU has answered.

**New programs.** On AArch64 the data cache is written back and all instruction
caches are invalidated before a program becomes executable. On RISC-V each CPU
executes `fence.i` before it enters user mode.

## Locks

`SpinLock` is the basic lock. `IrqSpinLock` also masks interrupts on the CPU that
holds it. Every lock that an interrupt handler takes must be an `IrqSpinLock` or be
taken with interrupts masked. Otherwise a handler can wait forever for a lock that
the code it interrupted holds.

Rules that keep the order free of cycles:

- A table of objects is locked only for a lookup, an insertion or a removal. The
  lookup returns a reference, and the table is unlocked before the object is locked.
- The queue of a channel is locked before a handle table.
- The state of a process is locked before its address space.
- The backing of a memory object is locked before an address space.
- No lock is held while a program runs.

Builds with debug assertions check all of this while they run and panic before a CPU waits
in a contradicting order, see [Tests](testing.md).

Console output uses a lock of its own. A panic goes on without it after a while, so a
report from inside a locked section still appears.

### CPUs that are stuck

Two CPUs check the others every 4 seconds, and less often while all of them sleep. A CPU
that has not run an urgent task for 10 seconds although it was asked to is reported on the
console and in ramoops, once, and again when it reacts:

```
cpu 2 has not reacted for 12004 ms, program 2, system call 2, locks made at kernel/src/userland.rs:879
```

The locks are those that the CPU holds or waits for, the last one at the end, and are only
known with debug assertions. Usually several CPUs are reported, because they wait for a lock
of the one that causes it: the one in a system call is the first to look at. A CPU that still
takes interrupts then prints the calls it is in, as after a panic. The check runs
in the timer interrupt and uses neither the heap nor a table of the kernel, so it still works
when their locks are the problem. Nothing is stopped or reset.

## Drivers and boards

The build combines `device.toml`, the devicetree and every `driver.toml` into a
static table. It fails if a node matches a driver that is not enabled, if two drivers
claim the same `compatible` string, or if a required device has no driver.

Devices are probed in the order of their dependencies in the devicetree. A cycle is
a build error. A device that fails to probe is reported and skipped, unless
`device.toml` lists it as required. Then the kernel records the error and stops.

All access to registers goes through `MmioRegion`, which checks bounds and alignment
and returns an error instead of faulting. `Register32` and `Register8` check the
alignment of their offset at compile time.

Kernel drivers are optional crates behind features. The board feature selects them.
[Writing a driver](writing-a-driver.md) and [Adding a board](adding-a-board.md) show
the steps.

**Buses.** A bus core under `bus/` finds its devices at runtime and gives each one to
the driver whose `driver.toml` names its ID. The first one is virtio, for the devices of a
hypervisor. The devicetree lists its slots, and an empty slot is not an error. USB and PCI
have no bus core yet.

**GPU.** A GPU driver will consist of a part in the kernel, which owns memory and
submission, and a part in user space. Programs will get buffers only as handles.
Nothing of it exists yet.

## Storage

```
file system → range → disk → driver
```

- A **driver** implements `BlockDevice` from `class/block/` and knows only its hardware.
- A **disk** checks each request once for all drivers and never gives the device more
  requests than it can take. Further ones wait.
- A **range** is a partition or a part of one. It can become smaller or read-only, but
  never the reverse, and it has no way to reach the blocks around it.

A request owns its buffer until the device has finished. Whoever waits for it can stop
waiting at any time, and the buffer still stays allocated until then. If the device fails
for good, the buffer is never used again, because the device might still write to it.

Interrupts of a disk are handled by an urgent task. When the kernel starts, it reads the
GUID partition table of every disk. It checks both checksums, uses the second copy when
the first one is damaged, and refuses a table with entries that overlap or leave the disk.

A write is durable only after a flush. The disk may complete requests in any order, so
whoever needs an order waits for one request before the next. The selftest checks this for
every moment at which the power could fail.

The first file system is EROFS, which is read-only. Files can be stored as they are, in
chunks, or compressed with LZ4. An image is input from outside, so a damaged one ends in an
error or in wrong contents, but never in an access outside the image. There is no cache
yet: every request reads the disk.

A program with a handle for a partition reads and writes it through its ring, straight into
its memory objects. `init` gets a handle for all disks and decides who else may use which
partition. [Handles, channels and user mode](handles.md) describes the operations.

The kernel does not start from a disk yet. RFC 0006 describes the plan.

## User programs

A process is created from an ELF file with a fixed set of handles and reaches nothing
else. There are no file descriptors, no `fork`, no signals and no user IDs.
[Handles, channels and user mode](handles.md) describes the objects, the rights and
every system call.

A process ends when it exits, faults, or when somebody with the right to do so ends it.
Processes form groups, which can be ended as a whole together with everything that their
members have started (RFC 0008). A process that is ended from outside releases its resources
itself: it is woken or interrupted and ends where it would have entered its program again.
The memory that a group uses and the number of its programs can be limited (RFC 0009).

### Initramfs

The first programs come from an uncompressed `cpio` archive in `newc` format. The
bootloader puts it into memory and names it in `linux,initrd-start` and
`linux,initrd-end` in `/chosen`. The kernel reads it in place and rejects the whole
archive if anything is wrong with it:

- at most 128 entries, with relative names of 1 to 255 bytes and no `..`
- no name twice, and all data inside the archive
- `TRAILER!!!` at the end, followed only by zeros

A leading `./` is ignored, and so are owner, time, type and permissions. The archive
is not signed, so it is trusted as much as the kernel image.

The kernel starts `/init`. Without an archive it prints `no init found` and stops.
The Galaxy A30s build carries a copy of the archive in the kernel, in case the
bootloader does not pass one.

`kernel/build.rs` builds the programs in `framework/userspace/` and writes the archive
to `target/<target>/<profile>/initramfs.cpio`.

### Services

The kernel offers the display and the input as services behind channels. Their
messages are defined in `idl/`, and RFC 0005 describes the language and the wire
format. A generator writes the Rust code for both sides.

`init` starts the console shell with handles for the log, the display and the input,
and starts it again after a crash, at most three times. The kernel text console stops
drawing once a program presents its first frame, and returns when that program ends.

## Interfaces and RFCs

Internal interfaces, the system calls and the IDL may change before 1.0. A change
that breaks users needs an RFC in `docs/rfc/`, and its commit names the number.

## What is missing

Writable file systems, networking, USB, PCI, GPU drivers, clocks, regulators and other
power management, demand paging, several threads per process, priorities and an energy
model for the scheduler, and running Linux programs.

On the Galaxy A30s, an earlier kernel passed its selftests on all eight cores and ran
the console shell. The initramfs, the display service and the input service have not
run on the phone yet.
