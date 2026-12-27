<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Architecture

This page explains how the kernel is built and why. It describes what exists today. When it
disagrees with the code, the code is right and this page has to be fixed.

- [The idea](#the-idea)
- [Boot](#boot)
- [Memory](#memory)
- [Traps, interrupts and time](#traps-interrupts-and-time)
- [Kernel tasks](#kernel-tasks)
- [Scheduling](#scheduling)
- [Several CPUs](#several-cpus)
- [Drivers and boards](#drivers-and-boards)
- [Storage](#storage)
- [When something goes wrong](#when-something-goes-wrong)
- [What is missing](#what-is-missing)

What programs see has pages of its own: [Programs and handles](programs.md), [System
calls](system-calls.md) and [Rings](rings.md).

## The idea

SpellX is a framekernel for AArch64 and RV64. All of the kernel shares one address space, as in a
monolithic kernel, but only one part of it may contain `unsafe` code.

```mermaid
flowchart TB
    programs["programs: init, shell, your own"]
    kernel["kernel/, storage/: handles, channels, scheduler, file systems"]
    drivers["class/, drivers/, bus/: one crate for each device"]
    framework["framework/: the only part with unsafe code"]
    hardware[hardware]
    programs -- system calls --> kernel
    kernel --> drivers
    kernel --> framework
    drivers --> framework
    framework --> hardware
```

- `framework/` turns the hardware and memory into typed objects such as `MmioRegion`, `Irq`,
  `FrameSpan` or `UserSpace`.
- Everything else, drivers included, is safe Rust with `#![forbid(unsafe_code)]` and can use only the
  objects that it was given.

A driver calls the framework with an ordinary function call, so this costs no more than a monolithic
kernel. The code that memory safety depends on stays small enough to review: `ci/unsafe-allowlist`
names its directories, `scripts/check-unsafe.sh` refuses `unsafe` anywhere else, and every unsafe
block says in a `SAFETY` comment why it is sound.

## Boot

1. The code in `framework/src/boot/` runs at the start of the image. It builds the smallest page
   tables that work, turns on the MMU and jumps to the upper half of the address space.
2. The framework finds the devicetree, copies it, and builds the real page tables.
3. The kernel gets a `BootContext`, probes the devices of the board, starts the other CPUs and then
   `/init`.

| | AArch64 | RISC-V |
|---|---|---|
| Started by | an Android bootloader or QEMU, as a Linux Image | OpenSBI |
| Mode | EL1. An entry at EL2 goes down to EL1 | S-mode |
| Devicetree in | `x0` | `a1`, with the number of the hart in `a0` |
| Load address | any. The code finds out where it is | `0x80200000` |

On AArch64, `kernel_load_address` in `device.toml` is only what the boot image says. Bootloaders do
not always follow it, so the kernel computes every mapping from the place where it runs. The first
page tables cover 32 MiB, and the linker checks that the kernel fits.

**Devicetree.** The kernel uses the devicetree of the firmware if there is a valid one, and otherwise
that of the board, which the build compiles into the kernel. A board can ask for its own with
`spellx,boot-source = "embedded"` in `/chosen`. The parser reads the blob in place and allocates
nothing (RFC 0003).

**CPUs.** On RISC-V, the kernel is built for `rv64gc` and leaves out a CPU that lacks a part of that or
that the devicetree calls disabled, like the small first one of the JH7110. It uses other extensions only
if all CPUs have them: Sstc for timers and Svpbmt for the memory of devices. Without them, timers go
through SBI.

## Memory

### Where it comes from

The frame allocator hands out frames of 4 KiB from at most 32 regions of RAM. It never touches the
kernel, the devicetree, the initramfs, ramoops and what the devicetree reserves. Frames are zeroed
first. `Frame`, `FrameRange` and `FrameSpan` own their memory and give it back when they are dropped.

The kernel heap sits on top. Objects of up to 1024 bytes share pages in seven size classes, and
larger ones get whole frames. Each CPU keeps up to 32 freed objects of every class, so most
allocations need no lock that another CPU wants.

The last 4 MiB belong to the kernel, and programs are refused before that. So are large allocations of the
kernel itself, like the copy of a file, which can end with an error. If the kernel still
runs out, it writes a panic record and stops.

### Address space

Both architectures use pages of 4 KiB. Programs live in the lower half of the address space and the
kernel in the upper half.

| | AArch64, 48 bits, 4 levels | RISC-V, Sv39 |
|---|---|---|
| Kernel | linked address + `0xffff800000000000` | `0xffffffc080200000` |
| All RAM | `0xffff880000000000`, 8 TiB | `0xffffffc800000000`, 128 GiB |
| Device registers | `0xffff900000000000`, 16 TiB | `0xffffffe800000000`, 64 GiB |
| Stacks, uncached memory | `0xffffa00000000000` | `0xfffffff800000000` |

RAM and registers appear in their areas at the start plus their physical address. What does not fit
is reported and not used. RAM is mapped in blocks of 1 GiB and 2 MiB where possible, which saves page
tables and entries in the TLB. The address of the kernel is not random.

### Protection

- No page is writable and executable. `Mapping` has no such variant, so the mistake cannot be
  written down. On AArch64, `SCTLR_EL1.WXN` enforces it too.
- Kernel code is read-only, and nothing but code is executable.
- What only changes while the kernel starts is read-only from then on: the page tables of the kernel, the
  initramfs, and a section for constants like the clock frequency and the functions that interrupts and
  traps call. Before the first CPU starts the others, `mm::seal` closes this section. A later write to it
  is a fault. Two kinds of page tables stay writable, because they change all the time: those of programs
  and those of the area for stacks.
- The kernel cannot reach the memory of a program by accident: `FEAT_PAN` prevents it on AArch64 and
  a clear `sstatus.SUM` on RISC-V. The Cortex-A53 and Cortex-A73 do not have PAN.
- Programs cannot mask interrupts and cannot read or set timers and performance counters. Every CPU
  closes these registers when it starts, because their value after a reset is not defined.

The boot log shows the result in the line `protections:`, and the selftest reads the registers again
on every CPU after programs have run.

### Stacks

| Stack | Size |
|---|---|
| kernel, first CPU | 64 KiB |
| kernel, other CPUs | 32 KiB |
| exceptions, each CPU | 64 KiB |
| kernel thread | 64 KiB |

The page below each stack is not mapped, so an overflow is a fault and not silent damage. Traps,
interrupts and system calls run on the exception stack.

### Memory for devices

A driver whose device reads and writes memory by itself gets an allocator that hands out three types.
Only they give out addresses for devices.

| Type | For | Who can access it |
|---|---|---|
| `DmaBuffer` | data | the CPU or the device, never both. Changing sides does the cache maintenance |
| `ProgramBuffer` | a part of the memory of a program | the device. The kernel gets no reference, because the program may change it at any time |
| `SharedArea` | descriptor rings | both, one value at a time. Uncached if the device does not see the cache |

`dma-coherent` and `dma-noncoherent` in the devicetree say whether a device sees the cache. Without
them, it does on RISC-V and does not on AArch64. A register write comes after all earlier writes to
memory.

A driver can still give its device a wrong length. Only an IOMMU could prevent that, and there is no
driver for one yet.

## Traps, interrupts and time

Each CPU finds its own data through `TPIDR_EL1` on AArch64 and `sscratch` on RISC-V. Programs can
change neither. The trap entry saves the integer registers, and the floating-point registers where
the kernel could overwrite them: always on AArch64, and for traps from programs on RISC-V.

**Interrupts.** The driver of the controller implements `IrqController`. All others only see an `Irq`
and wait for it. When an interrupt arrives, the framework claims it, disables the line, wakes the task
that waits and completes the interrupt. The line is enabled again when the driver waits for the next
one. The lock of the controller is held only for the claim and the completion.

The line goes to the CPU whose task waits, so the work needs no second interrupt to get there. Whoever starts
a driver chooses the CPU with it. Each disk gets another one.

A driver says after each interrupt whether its device had a reason for it. After a hundred in a row
without one, the line is enabled at most every 100 ms. A broken device thus cannot keep a CPU busy.

**Time.** There is no periodic tick. Each CPU programs its timer for the next deadline, which is the
end of a time slice or the first sleep that ends. A CPU with nothing to do sleeps until something
happens. AArch64 uses the physical timer of EL1, and RISC-V uses `stimecmp` or SBI.

`Timer::sleep` returns a future. The futures of a CPU form a list, sorted by deadline, that needs no
memory of its own. The deadlines of programs are in a second list, which one urgent task serves with a
single sleep (RFC 0007).

### Random numbers

The kernel collects noise: the seed of the firmware, the random instruction of the CPU, the times at which
interrupts arrive, how late short sleeps end, and whatever drivers add. No source is enough alone. The
noise goes into 32 pools in turn, and at most once in a second a new key is made from some of them. If
somebody finds out the key, the numbers become secret again after a while.

Every CPU makes numbers with ChaCha20 and a key of its own, and replaces the key before it returns them.
So nobody who reads the memory of the kernel can find out earlier ones. The line `random:` in the boot log
says how long it took to collect enough. [RFC 0014](rfc/0014-random-numbers.md) has the reasons.

## Kernel tasks

The methods of drivers are asynchronous. `executor::block_on` runs such a future on the spot and lets
the CPU sleep while it waits, which boot code and the console do. `task::spawn` makes it a task and
goes on.

Tasks run in kernel threads. Every CPU has two, with up to 64 tasks each:

| Thread | For | Gives up the CPU |
|---|---|---|
| urgent | short work that others wait for, such as the end of a disk request | when no task can go on |
| normal | everything else | after a time slice, or for an urgent task |

An interrupt that wakes an urgent task takes the CPU from a program or from the normal thread. The
normal thread and programs take turns. A task stays on the CPU where it was started, as long as that is on.

Waking a task sets a bit and may interrupt another CPU. It needs no memory and no lock, so interrupt
handlers can do it.

## Scheduling

Each CPU has a queue of its own for programs, with one entry for each of their threads. What this section
says about a program holds for each thread by itself. There is no global queue and no global lock.

**Where a program runs**

- A program runs on the CPU that needs the least energy for its work and is fast enough for it.
- A new program starts on the cheapest CPU that has nothing to do. If it computes for two time slices without
  sleeping, the CPU is too slow for it, and it moves up. When it wants less again, it moves back.
- A program that wakes up goes back to the CPU where it ran last if that is still the right one.
- If others wait there, or if a time slice is over while others wait, the program goes to a CPU that
  has nothing to do.
- A thread can limit the choice to some CPUs (RFC 0021).

The kernel measures how much a program computes, as an average that forgets half of it every 32 ms. A CPU is fast
enough if a fifth of it stays free. What work costs comes from `dynamic-power-coefficient` and
`capacity-dmips-mhz` in the devicetree. If the first one is missing, the slower CPU counts as the cheaper one. The rules
are in `framework/src/placement.rs`. They do not know that waking a sleeping cluster costs energy too, and
nobody has measured them on a device yet.

Work moves only at these moments. Two programs that exchange short messages stay on one CPU, and a CPU
without work never wakes up to look for some.

**Who is next**

A CPU divides its time among the groups of programs that stand next to each other, and each group
divides what it gets among the programs and groups inside. Every one of them has a clock that advances
while the CPU works for it, more slowly for a larger share. The scheduler takes the one that is
furthest behind. A program that has slept is put one time slice behind the others: it soon gets the
CPU, but nobody can save up time by sleeping. RFC 0010 has the rules, and `framework/src/share.rs` the
code.

Threads in a group can differ in priority. The clock of one with high priority runs eight times slower,
and with low priority eight times faster, so everybody gets something. If a thread wakes up that is more
urgent than the running one and has not had more time, it takes the CPU at once. Other groups lose
nothing, because the clock of the group does not know priorities. RFC 0018 has the reasons.

A program that sends a message with `channel_call` sleeps until the answer comes. Whoever gets the message is next on
this CPU, out of turn, but only until the time slice of the caller would have ended. The clocks count this time like any
other, so two programs that call each other gain nothing against the rest (RFC 0024).

A thread that waits for a lock names the owner, and the owner has its priority until the wait ends. The
kernel works out the priorities of all threads in the program again when such a wait begins or ends
(`kernel/src/userland/lending.rs`, RFC 0019).

**Reserved time**

A thread can reserve time, such as 1 ms in every 10 ms. As long as something is left in its period, it goes
before all others and before the normal tasks of the kernel. Among several, the one whose period ends first
is next. When its time is used up, it competes like everybody else until the next period.

The kernel promises at most half of each CPU, so this always works out. A thread that has reserved time stays on the
CPU that has promised it. The time slice of others ends early when a new period begins for a thread that waits.
`framework/src/reserve.rs` has the arithmetic, and RFC 0020 the reasons.

A share counts on each CPU by itself. A group that has a CPU for itself gets all of it, whatever its
share is.

**Not losing a wakeup**

A program that is about to sleep marks itself as sleeping and then looks once more for what it waits
for. The other side stores its data and then looks for sleepers. A full fence on both sides makes sure
that at least one of them sees the other.

Every object has a list of the programs that may wait for it, so a wakeup costs the same however many
programs exist.

## Several CPUs

The framework reads up to eight CPUs from the devicetree and starts them one after another through
PSCI or SBI. The first CPU is always number 0. One that does not answer within a second is counted as
failed, and the kernel goes on without it. How fast a CPU is comes from `capacity-dmips-mhz` or from a
table of known cores: 1000 for the Cortex-A73, 400 for the Cortex-A53.

**Removing a mapping.** The CPU that does it interrupts all others, and each of them drops its cached
translations and answers. The memory is used again only when all have answered. If one takes longer
than a second, the caller goes on and the memory waits alone.

**New programs.** Before code becomes executable, the data cache is written back and the instruction
caches are cleared. On RISC-V, each CPU runs `fence.i` before it enters a program.

**Switching CPUs off.** A program can say which CPUs are in use (`kernel/src/userland/cpus.rs`, RFC 0022). One that
is not wanted any more gives its threads to others, finishes the task that it is in the middle of, and asks
the firmware to switch it off. Until it is back, the first CPU serves its tasks and gets the interrupts of its devices.
On its return, it finds its queues and stacks as it has left them. The first CPU always stays on.

### Locks

`SpinLock` is the basic lock. `IrqSpinLock` also masks interrupts on the CPU that holds it, and every
lock that an interrupt handler takes must be one. Otherwise the handler could wait for ever for a lock
that belongs to the code that it interrupted. A kernel thread never loses the CPU while it holds a
lock.

Locks are taken in this order:

1. A table of objects, only to add or to remove something. It is unlocked before the object is locked.
2. The queue of a channel, before a table of handles.
3. The state of a process, or the memory of a memory object, before an address space.

Looking up an object takes no lock (`framework/src/slab.rs`), because every system call does it, on all CPUs at once. A
lookup only counts itself in the slot of the object while it takes a reference. Whoever removes an object
makes its key invalid and then waits for the lookups that have come before, which takes a few instructions. So CPUs that
use different objects do not slow each other down.

No lock is held while a program runs. Builds with debug assertions check the order while they run and
panic before two CPUs could wait for each other, see [Testing](testing.md#locks).

## Drivers and boards

A board is a folder with a devicetree and a `device.toml`, and each driver has a `driver.toml` with the
devices that it knows. The build combines them into a table and stops with an error if

- a device matches a driver that is not enabled,
- two drivers want the same device,
- a required device has no driver, or
- devices depend on each other in a circle.

At boot, the devices are probed in the order of their dependencies. One that fails is reported and
skipped, unless `device.toml` lists it as required.

Registers are only reached through `MmioRegion`, which checks every access and returns an error in
place of a fault. `Register32` and `Register8` check their alignment when they are compiled.

A **bus** finds its devices at boot and gives each one to the driver that names it. virtio is the only
one so far.

[Writing a driver](writing-a-driver.md) and [Adding a board](adding-a-board.md) go through the steps.

## Storage

```mermaid
flowchart LR
    program["program, through a ring"] --> range
    program --> erofs
    erofs[EROFS] --> tree["hash tree: finds changes"] --> range["range: a partition"] --> disk["disk: checks and queues"] --> driver
```

- A **driver** implements `BlockDevice` from `class/block/` and knows only its hardware.
- A **disk** checks each request once for all drivers and never gives the device more than it can
  take.
- A **range** is a partition or a part of one. It can become smaller or read-only but never the
  reverse, and there is no way from it to the blocks around it.

A request owns its buffer until the device has finished. Whoever waits for it can stop waiting, and the
buffer still stays allocated until then. If the device fails for good, the buffer is never used again,
because the device might still write to it.

The kernel reads the GUID partition table of every disk at boot. It checks both checksums, uses the
second copy if the first one is damaged, and refuses entries that overlap or leave the disk.

A write is durable only after a flush, and the disk may finish requests in any order. Whoever needs an
order waits for one request before the next.

EROFS is the only file system. It is read-only and can compress files with LZ4. A damaged image ends in
an error or in wrong contents, but never in an access outside the image.

A **hash tree** between the two finds every change of an image. The kernel compares each block with its
hash whenever it reads the block, and the hash with those above it, up to a root that must come from a
place that is trusted. The hashes that were used last stay in memory. The format is that of dm-verity in
Linux, so `veritysetup` makes the trees. A file system works with a tree or without one.

Programs reach files through handles for directories (RFC 0012). A few tasks of normal priority on every
CPU do this work, because decompressing and hashing take long enough that they have to take turns with
programs. They read into memory of the kernel and copy from there, so that no program can change data
that the kernel still works with.

Between a file system and its partition lies a **cache**, in pieces of 64 KiB. It holds the image as it is
on the disk, so directories too, and with a hash tree only what has passed the check. Compressed files take
less room there, but are decompressed for every read. All file systems share it:

- It never takes more than a quarter of the memory, and only while an eighth of it is free anyway.
- An allocation for a program that would fail empties the cache first, as far as needed. So a program never
  gets an error because of it.
- Pieces that were needed only once go first. One large file does not push out what is needed all the time.
- The pieces of a file system go when nobody has a file of it open any more. Until then, nobody should
  change its partition, because changes are seen late or never.

The kernel does not start from a disk yet. RFC 0006 has the plan.

## When something goes wrong

**The log.** Each message of the kernel has a time, an area and a level: error, warning, info or debug.

```text
[    0.411706] disk: 0: 32 MiB, block size 512, partitions: 2
[    1.093581] warning: irq: 48: 100 in a row without a reason, slowed down
```

The time is that since the start of the machine, and zero until the kernel knows its timer. The console
shows everything but debug. `log=` on the command line changes that, for all areas or for single ones:
with `log=warning,disk=debug` it shows errors and warnings, and everything about disks. The latest 4 KiB
of what it does not show stay in memory, and follow the report if the kernel fails.

In the code, `framework::warning!("disk", "...")` writes a warning. A message never holds what a person
types or what a program keeps for itself.

**A program does something forbidden.** The kernel ends it, prints one line and goes on. If another program watches it
(`kernel/src/userland/watches.rs`, RFC 0023), only the thread stops, and the watcher decides.

**The kernel itself faults or panics.** It prints the reason, the registers and the calls that led
there, and stops:

```text
fault: data abort (translation) at 0x0000000000000010 pc=0xffff80004005ace4 mode=EL1
backtrace:
  0xffff80004005ace4 memcpy+0xd8
  0xffff800040019490 spellx::userland::syscall_channel_read+0x38
  0xffff800040011fb8 spellx::userland::dispatch_syscall+0x2d4
  0xffff8000400146a4 spellx::userland::user_trap_handler+0x218
  0xffff8000400521e8 spellx_exception_entry+0xd0
  program at 0x00000000000119ec
```

- After an interrupt, `interrupted:` comes before the code that it interrupted.
- A function that the compiler has merged into its caller does not show. `llvm-addr2line -fipCe
  <kernel> <address>` finds it and the line of the source, with the kernel file of the same build.
- The calls come from the frame pointers on the stack. `scripts/kernel-linker.sh` links the kernel
  twice to put the names of its functions into it.

The report goes to the console and to ramoops, a piece of RAM that survives a reset, in the format of
Linux. Another system, such as a recovery image, can read it afterwards.

**A CPU is stuck.** Two CPUs check the others every four seconds, and less often while all of them
sleep. One that has not run an urgent task for ten seconds is reported once, with what it was doing, and
again when it reacts:

```text
cpu 2 has not reacted for 12004 ms, program 2, system call 2, locks made at kernel/src/userland.rs:879
```

The locks are those that the CPU holds or waits for, the last one at the end. Only builds with debug
assertions know them. If several CPUs are reported, they usually wait for a lock of one of them, so
look first at the one that is in a system call. A CPU that still takes interrupts also prints its
calls. Nothing is stopped or reset.

## What is missing

Writable file systems, networking, USB, PCI, graphics beyond a framebuffer, clocks, regulators and
other power management, demand paging, priorities and deadlines for programs, and running Linux programs.

Interfaces inside the kernel, system calls and the IDL may change before 1.0. A change that breaks
users needs an [RFC](rfc/README.md), and its commit names the number.
