<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Programs and handles

This page explains what a program can do on SpellX and why it works this way. To write one, start
with [Writing a program](writing-a-program.md). The exact numbers are in
[System calls](system-calls.md) and [Rings](rings.md).

## The idea

A program can use only what it was given. It has no way to ask for something by name: there is no
global file tree, no list of processes and no superuser. What it was given are **handles**, and a
handle always means one object of the kernel together with the right to do certain things with it.

```mermaid
flowchart LR
    init -- "log, display, keys" --> shell
    init -- "one partition" --> storage[a file service]
    init -- "log, one end of a channel" --> hello
```

`init` is the first program. The kernel gives it handles for everything that programs can use, and
it passes on to others only what each of them needs. The shell above can draw and read keys, but it
cannot reach a disk, because nobody gave it a handle for one.

There are no file descriptors, no `fork`, no signals and no user IDs.

## Handles

A handle is a number of 64 bits that means something only in the program that owns it. The lower
half is a place in the table of handles, which has up to 4096 places. The upper half is a generation that
changes whenever the place is used again, so an old number fails with `ERR_BAD_HANDLE` and never
reaches a new object by accident.

- **Duplicating.** `handle_duplicate` makes a second handle for the same object, with the same rights
  or fewer. Nothing can add a right.
- **Passing on.** A handle that is sent in a message or given to a new program moves: the sender does
  not have it any more. Whoever wants to keep an object duplicates the handle first.
- **Lending.** `handle_lend` makes a handle that can be [taken back](#lending).
- **Closing.** `handle_close` gives the place back. An object goes away with its last use.

A program finds its first handles in the places 0, 1, 2 and so on, in the order in which its parent
listed them. `initial_handle(n)` of the runtime computes the number.

### Rights

| Right | Lets the program |
|---|---|
| READ | receive messages, read memory, a file, a directory, a partition or how much a group uses |
| WRITE | send messages, write memory or a partition, use a ring, start programs in a group |
| DUPLICATE | make another handle |
| TRANSFER | pass the handle on |
| MAP | map memory |
| WAIT | wait for an event or for the end of a process or a thread |
| SIGNAL | signal an event, or end the wait of a thread |
| EXECUTE | start a program from this memory, this file or something in this directory or partition |
| KILL | end a process, a group or a loan, and limit a group |

## Objects

| Object | Purpose | Comes from | Possible rights |
|---|---|---|---|
| Process | a running program | `spawn` | READ, WRITE, DUPLICATE, TRANSFER, WAIT, KILL |
| Thread | one [thread](#threads) of a program | `thread_create` | DUPLICATE, TRANSFER, WAIT, SIGNAL |
| Group | several programs that are limited or ended together | `group_create` | READ, WRITE, DUPLICATE, TRANSFER, KILL |
| Channel | one end of a connection for messages | `channel_create` | READ, WRITE, DUPLICATE, TRANSFER |
| Event | a counter to wake somebody up | `event_create` | WAIT, SIGNAL, DUPLICATE, TRANSFER |
| Memory | memory that programs can share | `memory_create`, `initramfs_open` | READ, WRITE, DUPLICATE, TRANSFER, MAP, EXECUTE |
| Initramfs | the files that the bootloader has loaded | the kernel, for `init` | READ, DUPLICATE, TRANSFER |
| Disks | all partitions | the kernel, for `init` | READ, WRITE, DUPLICATE, TRANSFER, EXECUTE |
| Cpus | which CPUs are on | the kernel, for `init` | WRITE, DUPLICATE, TRANSFER |
| Block | one partition | `partition_open` | READ, WRITE, DUPLICATE, TRANSFER, EXECUTE |
| Watch | the way to handle the faults of a process | `process_watch` | READ, WRITE, DUPLICATE, TRANSFER |
| Loan | the way to take back a lent handle | `handle_lend` | DUPLICATE, TRANSFER, KILL |
| Node | a file or a directory | a [ring](rings.md#files-and-directories) | READ, DUPLICATE, TRANSFER, EXECUTE |

A new object comes with all rights that are possible for it, with these exceptions: memory from
`memory_create` has no EXECUTE, memory from `initramfs_open` has only READ and EXECUTE, a partition
has the rights of the handle for all disks, without WRITE if the disk is read-only, and for a file or
a directory the program says which rights it wants, up to those of the handle that it comes from.

### Channels

A channel has two ends, and what is written to one can be read from the other. A message has at most
256 bytes and 4 handles, and stays whole: one write is one read. Each end keeps up to 8 messages
that nobody has read yet. When this queue is full, a write fails with `ERR_NO_SPACE` and the sender
decides what to do.

Whoever asks something and needs the answer before it can go on uses `channel_call`. It sends the message,
sleeps until the next one comes, and lets the other program run at once on this CPU. A service answers with the same
call and gets the next question from it. See [RFC 0024](rfc/0024-calls-through-a-channel.md).

When the last handle for one end is closed, the other can still read what has arrived. After that,
both reading and writing fail with `ERR_PEER_CLOSED`.

A channel can carry channels. The kernel refuses a message that would put a channel into its own
queue, even through others, because nobody could ever read it.

### Events

An event counts signals. `event_signal` adds one, and `event_wait` takes one or sleeps until there
is one. A signal that comes before anybody waits is not lost, and each signal wakes one waiter.

### Memory

A memory object holds up to 16 MiB, filled with zeros at first. `memory_map` makes it appear in the
address space of the program. If another program gets a handle for it, both see the same memory. A
mapping is never executable, and the page behind each one stays free, so that running over the end
is a fault.

This is also the way to send more than fits into a message, without a copy. Fill the memory, unmap it, call
`memory_seal`, and send the handle. From then on nobody can change the contents, and the receiver asks `memory_info`
whether this is so and how large the memory is. Memory that is not sealed can change at any moment, even
between two reads, so copy what you want to check. In the runtime, `memory_with` and `Sealed` do all this. See
[RFC 0025](rfc/0025-memory-that-nobody-changes.md).

### Processes and groups

A process has its own address space and its own table of handles. It starts with the handles that
its parent lists and with nothing else, and with one thread. It can start more, see [below](#threads).

It ends when it calls `exit`, when it does something that the CPU refuses, or when somebody with the
KILL right ends it. A crash prints one line and leaves everything else running. Whoever has a handle
with WAIT learns the exit code: 254 after a crash, 253 when somebody has ended the process. Another program
can look at a crash first, see [Watching a program](#watching-a-program).

Every process belongs to the group of its parent, or to one that the parent chose. It cannot leave.
Groups can lie inside each other, eight deep. For a group, whoever has KILL can

- end all programs in it at once, also those that they have started,
- limit the memory that they use together and how many of them run,
- set which share of the CPUs the group gets compared with others.

RFCs [0008](rfc/0008-ending-programs.md), [0009](rfc/0009-limits-for-groups.md) and
[0010](rfc/0010-shares-of-the-cpus.md) give the reasons.

### Threads

`thread_create` starts another thread in the program, which can have up to 256. They share memory and
handles, and different CPUs can run them at the same time. A thread needs a stack in memory that the program has
mapped, and it can have a number for data of its own, the thread pointer. `Thread` in the runtime takes care
of the stack.

The handle of a thread tells when it has ended, with `process_wait` or in a ring, and can end its waits. Nobody can end
a single thread from outside. `exit` and a crash end the whole program with all its threads, `thread_exit` ends one of
them, and the program ends with the last. [RFC 0015](rfc/0015-several-threads.md) has the reasons.

Threads share data with atomic numbers and locks. `sync::Mutex` in the runtime calls the kernel only if a thread
has to wait: `address_wait` sleeps until a number in memory changes, and `address_wake` ends that. This works
between programs too, if they share the memory. See [RFC 0016](rfc/0016-waiting-for-a-value.md).

A thread can say how urgent it is with `thread_priority`. One that draws the screen or answers the user takes
high: it gets the CPU as soon as it wakes up. One that compresses files in the background takes low: it
gets little while others compute, but never nothing. This needs no right, because a priority only
divides what the group gets. A program that you do not trust belongs into a group of its own. See
[RFC 0018](rfc/0018-priorities-of-threads.md).

If an urgent thread waits for a `Mutex` that a slow one has, the slow one is as urgent until it opens the lock.
See [RFC 0019](rfc/0019-lending-a-priority.md).

Sound is broken if it comes too late, however urgent it was. For this, a thread reserves time with `thread_reserve`,
such as 1 ms in every 10 ms. Then it gets this, whatever others do. A group may only reserve time after somebody
with KILL has allowed it with `group_limit`. See [RFC 0020](rfc/0020-reserved-time.md).

The kernel chooses the CPU for a thread. If the program knows better, it limits the choice with `thread_cpus`, and
`cpu_info` tells how fast each CPU is. See [RFC 0021](rfc/0021-choosing-cpus.md).

A program with the handle for all CPUs switches some of them off and on again with `cpus_use`, for example to save
power. Threads do not notice, except that they get less time: one whose CPUs are all off runs on the first CPU
until one of them is back. See [RFC 0022](rfc/0022-switching-cpus-off.md).

### Watching a program

With a handle for a process that has READ and WRITE, `process_watch` makes a Watch. From then on, a thread of this
process that does something that the CPU refuses stops, and the event of the watcher gets a signal. The watcher

1. gets the reason, the address and all registers with `fault_read`,
2. looks at the memory with `watch_read`, or changes it with `watch_write`,
3. lets the thread go on with `fault_answer`, with the same registers or others, or ends the program.

This is enough for a program that reports crashes, for one that emulates an instruction, and for the first
half of a debugger: `brk` or `ebreak` in the code stops there. Setting breakpoints in a program that runs, or stopping
it at any moment, is not possible yet.

If the watcher ends or closes its last handle, a program that is stopped at this moment ends like after any
crash. A Watch gives access to everything that the other program knows, so leave out READ and WRITE when you pass on a handle
for a process. See [RFC 0023](rfc/0023-watching-a-program.md).

### Partitions

A handle for all disks opens single partitions with `partition_open`. A service that keeps files
gets the handle for its own partition and cannot touch the others. Data moves straight between the
disk and a memory object, through a [ring](rings.md).

### Files and directories

Whoever has a partition with a file system can open its root directory, and from a directory the files
and directories below. A path starts at a handle and only goes down, so a program that was given the
directory `applications/editor` cannot even name anything outside of it. There is no mounting:
to show a program some files, give it a handle for their directory.

To start a program from a file, let the kernel load the file into a memory object and give this to
`spawn`. This takes EXECUTE at every step, from the partition to the file, so a program can be allowed to
read files and still not to start any of them. [Rings](rings.md#files-and-directories) describes the
operations.

### Lending

A handle that was passed on is gone for good, and the other program can pass it on again. To keep control
of it, lend it: `handle_lend` returns a handle for the other program and a loan to keep. The loan is over
when somebody ends it with `kill`, or when nobody has a handle for it any more, so also when the lender
ends.

Then the lent handle fails with `ERR_REVOKED`, wherever it is by now, and so do all copies of it. Files and
partitions that were opened with it are closed off too, programs that wait with it wake up with this
error, and memory that was mapped with it disappears, so touching it is a fault. What the other program has
read it still knows, and programs that it has started run on.

An operation of a disk or a file that has already begun can still write into lent memory. Take new memory
instead of using the old for something else. RFC [0013](rfc/0013-lending-handles.md) gives the reasons.

## Waiting

`channel_read`, `event_wait`, `process_wait` and `sleep_until` each wait for one thing, and all of them can have a
deadline. A program that has to wait for several uses a ring: it writes down everything that it is interested in,
and one call sleeps until something has happened.

A program that wants to end its threads in good order cancels their waits with `thread_cancel`. The thread gets
`ERR_CANCELED`, now or as soon as it wants to sleep, and can then clean up. [RFC 0026](rfc/0026-waits-that-end.md) has the
details.

Time is counted in nanoseconds from about the start of the machine. A deadline is a point in time
and not a duration, so that something that repeats does not drift. RFC
[0007](rfc/0007-program-clocks-and-timers.md) describes the clock.

## What the kernel checks

- **Pointers.** The kernel never follows an address that a program gives it. It looks the range up
  in the page tables of the program and copies through its own mapping of memory. It copies first
  and checks afterwards, so a program cannot change data between the check and the use.
- **Memory.** No page is writable and executable. Programs cannot take the last 4 MiB of memory,
  which belong to the kernel. The calls that need more fail with `ERR_NO_MEMORY`, and those that
  only read, wait or close keep working.
- **Registers.** A new program starts with zero in every register except for the stack pointer and
  its argument. The floating-point registers and the thread pointer belong to each program alone.

A program can only harm itself with a wrong argument. The selftest calls the kernel with random ones
to check this.

## The first program

The kernel starts `/init` from the initramfs and gives it these handles:

| Place | Object | Rights | Used for |
|---|---|---|---|
| 0 | log | WRITE, DUPLICATE, TRANSFER | text, or events of `idl/shell.idl` |
| 1 | initramfs | READ, DUPLICATE, TRANSFER | `initramfs_open` |
| 2 | display | READ, WRITE, DUPLICATE, TRANSFER | the messages of `idl/display.idl` |
| 3 | keys | READ, DUPLICATE, TRANSFER | the messages of `idl/input.idl` |
| 4 | all disks | READ, WRITE, DUPLICATE, TRANSFER, EXECUTE | `partition_open` |
| 5 | all CPUs | WRITE, DUPLICATE, TRANSFER | `cpus_use` |
| 6 | terminal, only with a serial port | READ, WRITE, DUPLICATE, TRANSFER | the bytes from and to the serial port |

The log, the display, the keys and the terminal are channels with the kernel at the other end. The log takes no
handles. It holds up to 8 KiB that the kernel has not printed yet, and after that a write fails with
`ERR_NO_SPACE`.

`init` starts a menu if there is a screen and a prompt for commands if there is a serial port. Each gets
only the handles that it needs, and is started again after a crash, at most three times. [Screen, keys and
serial port](console.md) describes these services.

An initramfs is an uncompressed `cpio` archive in the `newc` format. The kernel reads it in place and
refuses the whole archive if anything is wrong with it:

- It has at most 128 entries, with relative names of 1 to 255 bytes and without `..`.
- No name appears twice, and all data lies inside the archive.
- `TRAILER!!!` ends it, followed only by zeros.

A leading `./` is ignored, and so are owners, times, types and permissions. The archive has no
signature, so it is trusted as much as the kernel image.

## Address space

| Address | Content |
|---|---|
| `0x0001_0000` | the program, as its ELF file says |
| `0x000f_0000` to `0x0010_0000` | the stack, 64 KiB |
| from `0x1000_0000` | mappings, each at the lowest free place |

The kernel accepts static ELF files for its own architecture with up to 64 program headers. Segments
start at a page boundary, lie below the stack, do not overlap, can be read and are not both writable and
executable.
