<!-- SPDX-License-Identifier: GPL-2.0-only -->

# System calls

This is the reference for the interface between programs and the kernel. [Programs and
handles](programs.md) explains the ideas behind it, and [Rings](rings.md) describes the shared memory
that `ring_enter` works on.

The numbers live in `framework/src/user_abi.rs`, which the kernel and the runtime for programs
share, and a test compares this page with them. The interface may still change before 1.0.

## Convention

| | AArch64 | RISC-V |
|---|---|---|
| instruction | `svc #0` | `ecall` |
| number of the call | `x8` | `a7` |
| arguments | `x0` to `x5` | `a0` to `a5` |
| results | `x0` and `x1` | `a0` and `a1` |

A negative first result is an error. Calls with one result set the second one to 0. The kernel keeps
all other registers as they are.

In the tables below, *Needs* is the right that the first handle must have. These errors are possible
wherever they make sense and are not repeated for each call:

| Error | Reason |
|---|---|
| `ERR_BAD_HANDLE` | the handle does not exist, was closed, or means an object of another type |
| `ERR_ACCESS_DENIED` | the handle lacks a right |
| `ERR_BAD_POINTER` | the program may not read or write this memory |
| `ERR_NO_MEMORY` | the machine has no memory left for programs, or the group has reached its limit |
| `ERR_NO_SPACE` | the table of handles is full |

For handles of the wrong type, `memory_map`, `ring_enter`, `process_wait`, `initramfs_open`,
`partition_open` and `spawn` return `ERR_INVALID_ARGUMENT` instead.

### Waiting

`channel_read`, `channel_call`, `event_wait`, `process_wait`, `ring_enter` and `address_wait` can sleep. They all take
a `deadline`, in nanoseconds on the [clock](#time) of the system, and fail with `ERR_TIMED_OUT` when it comes
first. `slack` allows the kernel to be late by this many nanoseconds. With a deadline of 0, the call takes what is there and
does not sleep, and with `NO_DEADLINE`, the largest number, it waits for as long as it takes.

Another thread can end the wait with `thread_cancel`, and then the call fails with `ERR_CANCELED`. This is also possible
for `sleep_until`, but not for `address_wait`. Either way, whatever comes later is there for the next call.

## Handles

| No. | Call | Needs | Result |
|---|---|---|---|
| 4 | `handle_duplicate` (`handle`, `rights`) | DUPLICATE | the new handle |
| 5 | `handle_close` (`handle`) | | 0 |
| 6 | `handle_rights` (`handle`) | | the rights as a number |
| 27 | `handle_lend` (`handle`, `rights`) | DUPLICATE | the lent handle and the loan |

`handle_duplicate` fails with `ERR_ACCESS_DENIED` if `rights` is 0 or contains one that the original
does not have. So does `handle_lend`.

`handle_lend` makes a second handle that can be [taken back](programs.md#lending). Ending the loan with
`kill`, or closing the last handle for it, makes the lent one fail with `ERR_REVOKED`. This is the case for
every call that uses it, except `handle_close`. A loan can be lent on, eight deep, and after that the call
fails with `ERR_NO_SPACE`.

## Channels

| No. | Call | Needs | Result |
|---|---|---|---|
| 1 | `channel_create` () | | the handles of both ends |
| 2 | `channel_write` (`channel`, `bytes`, `length`, `handles`, `count`) | WRITE | the number of bytes |
| 3 | `channel_read` (`channel`, `bytes`, `length`, `handles`, `count`, `deadline`) | READ | the number of bytes, the number of handles |
| 43 | `channel_call` (`channel`, `call`, `deadline`, `slack`) | READ, WRITE | like `channel_read` |

`channel_write` sends one message and never waits. `handles` points to `count` handles of 64 bits
each, which need TRANSFER and move into the message. If the call fails, the program still has them.

| Error of `channel_write` | Reason |
|---|---|
| `ERR_MESSAGE_TOO_LARGE` | more than 256 bytes or 4 handles |
| `ERR_NO_SPACE` | 8 messages already wait, or the channels in the message contain more than 64 others |
| `ERR_PEER_CLOSED` | nobody can read it any more |
| `ERR_INVALID_ARGUMENT` | a handle is listed twice, or the channel would end up in its own queue |
| `ERR_UNSUPPORTED` | handles for the log of the kernel |

`channel_read` takes the oldest message and sleeps until there is one. `length` and `count` say how
much room the program has. The received handles are new ones, and their numbers are written to
`handles`.

| Error of `channel_read` | Reason |
|---|---|
| `ERR_MESSAGE_TOO_LARGE` | the message has more than `length` bytes. It stays in the queue |
| `ERR_NO_SPACE` | the message has more handles than `count` or the table of handles has room for. It stays in the queue |
| `ERR_PEER_CLOSED` | the queue is empty, and nobody can write any more |

`channel_call` does what `channel_write` and `channel_read` do one after the other, and passes the CPU on in
between. Use it for a question and its answer, and in a service for the answer and the next question. `call` points
to eight numbers of 64 bits: `bytes`, `length`, `handles` and `count` of the message, and the same for what comes
back. The errors are those of both. After an error, the second result is 1 if the message was sent, and 0 if
not.

The next message counts as the answer, so only one thread at a time should call through a channel.

## Events

| No. | Call | Needs | Result |
|---|---|---|---|
| 10 | `event_create` () | | the handle |
| 11 | `event_wait` (`event`, `deadline`, `slack`) | WAIT | 0 |
| 12 | `event_signal` (`event`) | SIGNAL | 0 |

`event_wait` takes one signal and sleeps until there is one.

## Memory

| No. | Call | Needs | Result |
|---|---|---|---|
| 7 | `memory_create` (`size`) | | the handle |
| 8 | `memory_map` (`memory`) | MAP, READ | the address |
| 16 | `memory_unmap` (`address`) | | 0 |
| 44 | `memory_seal` (`memory`) | WRITE | 0 |
| 45 | `memory_info` (`memory`) | READ | the size in bytes, 1 if it is sealed |
| 17 | `initramfs_open` (`initramfs`, `path`, `length`) | READ | a handle for the file |

- `memory_create` takes from 1 byte to 16 MiB, otherwise it fails with `ERR_INVALID_ARGUMENT`. The
  size is rounded up to whole pages of 4 KiB, and all bytes are zero.
- `memory_map` maps the whole object. Programs can write to it if the handle has WRITE. It fails with
  `ERR_NO_SPACE` when the address space is full, and with `ERR_INVALID_ARGUMENT` for a file of the
  initramfs.
- `memory_unmap` needs the address that `memory_map` returned and removes the whole mapping. When it
  returns, no CPU can reach the memory through this address any more. Do not unmap a buffer that a
  waiting ring operation still writes to.
- `memory_seal` makes sure that nobody can change the memory any more. It fails with `ERR_IN_USE` as long as a program
  has it mapped with WRITE or a disk works with it, and with `ERR_INVALID_ARGUMENT` for memory that was used as a
  ring. Afterwards every new mapping is read-only, and operations that would write to the memory fail with
  `ERR_ACCESS_DENIED`. It cannot be undone.
- `memory_info` tells the size and whether the memory is sealed. Loaded files are sealed from the start.
- `initramfs_open` finds a file by its path of 1 to 64 bytes. A `/` or `./` at the beginning does not
  matter. It fails with `ERR_NOT_FOUND` if there is no such file, and with `ERR_UNSUPPORTED` if the
  archive is damaged. The handle can be given to `spawn`.

## Programs

| No. | Call | Needs | Result |
|---|---|---|---|
| 13 | `spawn` (`image`, `handles`, `count`, `argument`, `group`) | EXECUTE | the handle of the process, its number |
| 0 | `exit` (`code`) | | never returns |
| 14 | `process_wait` (`process`, `deadline`, `slack`) | WAIT | the exit code |
| 22 | `kill` (`target`) | KILL | 0 |
| 15 | `yield` () | | 0 |
| 29 | `thread_create` (`entry`, `stack`, `argument`, `thread_pointer`) | | the handle of the thread |
| 30 | `thread_exit` (`code`) | | never returns |
| 33 | `thread_priority` (`priority`) | | what it was before |
| 34 | `thread_reserve` (`budget`, `period`) | | 0 |
| 35 | `thread_cpus` (`cpus`) | | what was allowed before, the CPUs in use |
| 36 | `cpu_info` (`cpu`) | | how fast it is, its cluster |
| 37 | `cpus_use` (`cpus`, `set`) | WRITE | the CPUs in use before, and now |
| 46 | `thread_cancel` (`thread`) | SIGNAL | 0 |

- `spawn` starts the program in the memory object `image`. The listed handles need TRANSFER and move
  into the new program, in this order. The handle for the image is closed. If the call fails because
  of its arguments, the program keeps all of them. `argument` is a number for the new program, and
  `group` is a Group handle with WRITE, or 0 for the group of the caller.
- `exit` ends the program with all its threads. It keeps only the low 8 bits of `code`, and so does
  `thread_exit`.
- `thread_create` starts a thread at `entry` with `argument` in the first register and its number in the
  second. No other thread has the same number. `stack` is the end of memory that the program has mapped for
  it, a multiple of 16. `thread_pointer` goes into `TPIDR_EL0` or `tp`. The call fails with `ERR_NO_SPACE` if the program has 256 threads.
- `thread_exit` ends only the thread that calls it. With the last one, the program ends too, with this code.
- `thread_priority` says how urgent the calling thread is: 0 for low, 1 for normal, 2 for high. A program
  starts with normal, and a new thread with the priority of the one that starts it.
- `thread_reserve` gives the calling thread `budget` nanoseconds of a CPU in every `period`, whatever others do.
  Both 0 gives the time back. The call fails with `ERR_NO_SPACE` if no CPU has so much left or if the group of
  the program must not reserve so much, see `group_limit`. A thread that has reserved time has high priority for
  the rest, and `yield` ends its time in the current period.
- `thread_cpus` lets the calling thread run only on CPUs whose bit is set. A program starts with all of them, and
  a new thread with those of the one that starts it. The call fails with `ERR_INVALID_ARGUMENT` if none of
  them exists, and with `ERR_NO_SPACE` if the reserved time of the thread has no room there.
- `cpu_info` compares CPUs: 1024 is the fastest that there can be. It fails with `ERR_NOT_FOUND` if there is no
  such CPU.
- `cpus_use` switches off all CPUs whose bit is not set, and the others on. The first one, number 0, always stays on.
  Threads go on elsewhere. The call fails with `ERR_NO_SPACE` if the reserved time of a thread has no room on
  the CPUs that stay.
- `process_wait` sleeps until the process or the thread has ended. A process cannot wait for itself:
  `ERR_INVALID_ARGUMENT`.
- `thread_cancel` ends the [wait](#waiting) of a thread with `ERR_CANCELED`. If the thread does not wait, this happens
  to its next wait.
- `kill` ends a process, a loan, or every process in a group and in the groups inside it. It does not wait
  for the end, but none of them runs its own code again. Ending something that has already ended
  succeeds.
- `yield` lets another program run first.

| Error of `spawn` | Reason |
|---|---|
| `ERR_INVALID_ARGUMENT` | the image is not a valid program, or a handle is listed twice |
| `ERR_BAD_HANDLE` | a handle does not exist, or another thread has closed it in the meantime |
| `ERR_NO_SPACE` | more than 8 handles, or the group has as many programs as it may |
| `ERR_CANCELED` | the group has been ended |

## Faults of other programs

| No. | Call | Needs | Result |
|---|---|---|---|
| 38 | `process_watch` (`process`, `event`) | READ, WRITE | the handle |
| 39 | `fault_read` (`watch`, `fault`) | READ | the number of the thread |
| 40 | `fault_answer` (`watch`, `thread`, `action`, `registers`) | WRITE | 0 |
| 41 | `watch_read` (`watch`, `address`, `buffer`, `length`) | READ | `length` |
| 42 | `watch_write` (`watch`, `address`, `buffer`, `length`) | WRITE | `length` |

- After `process_watch`, a fault stops the thread, and `event`, which needs SIGNAL, gets a signal. The call fails with
  `ERR_NO_SPACE` if somebody else watches the process.
- `fault_read` writes the oldest fault that nobody has read yet to `fault`. It fails with `ERR_NOT_FOUND` if there is
  none, and never waits.
- `fault_answer` is for a thread whose fault was read, otherwise it fails with `ERR_NOT_FOUND`. `action` is
  `FAULT_END`, 0, to end the program with the exit code 254, or `FAULT_CONTINUE`, 1. Then `registers` points to new
  registers, or is 0 for those that the thread has. It repeats the instruction at its program counter.
- `watch_read` and `watch_write` copy up to 64 KiB from and to `address` in the other program, as far as it could do
  that itself. Its code cannot be changed.

When the program has ended, all of them fail with `ERR_CANCELED`. Closing the last handle for the Watch, or the end of
the loan if the process was lent, ends the program if one of its threads is stopped.

`fault_read` writes this description:

| Offset | Size | Field | Content |
|---|---|---|---|
| 0 | 4 | `thread` | the number of the thread |
| 4 | 4 | `kind` | what it did, see below |
| 8 | 8 | `address` | the memory that it wanted to use, or the instruction |
| 16 | 800 | `registers` | as follows |

The registers have the same places on both architectures. What one of them does not have is 0, and new values
for it are ignored.

| Offset | Size | Field | AArch64 | RISC-V |
|---|---|---|---|---|
| 0 | 256 | `general` | `x0` to `x30`, `sp` | `x0` to `x31` |
| 256 | 8 | `program_counter` | `pc` | `pc` |
| 264 | 8 | `flags` | N, Z, C and V, in bits 31 to 28 | |
| 272 | 8 | `thread_pointer` | `TPIDR_EL0` | |
| 280 | 4 | `float_control` | `FPCR` | `fcsr` |
| 284 | 4 | `float_status` | `FPSR` | |
| 288 | 512 | `float` | `v0` to `v31`, 16 bytes each | `f0` to `f31`, in the first 8 bytes of 16 |

| `kind` | Name | The thread |
|---|---|---|
| 1 | `FAULT_READ` | read memory that it does not have |
| 2 | `FAULT_WRITE` | wrote to memory that it does not have or may only read |
| 3 | `FAULT_EXECUTE` | jumped to something that is no code |
| 4 | `FAULT_ALIGNMENT` | used an address that is no multiple of what it has to be |
| 5 | `FAULT_INSTRUCTION` | executed an instruction that does not exist or is not allowed |
| 6 | `FAULT_BREAKPOINT` | reached `brk` or `ebreak` |
| 7 | `FAULT_OTHER` | did something else |

## Groups

| No. | Call | Needs | Result |
|---|---|---|---|
| 23 | `group_create` () | | the handle |
| 24 | `group_limit` (`group`, `resource`, `limit`) | KILL | 0 |
| 25 | `group_usage` (`group`, `resource`) | READ | how much is in use |
| 26 | `group_share` (`group`, `share`) | KILL | 0 |

- `group_create` makes a group inside that of the caller. It fails with `ERR_NO_SPACE` if that would
  be the ninth level, and with `ERR_CANCELED` if the group of the caller has been ended.
- `group_limit` holds for all programs in the group and in those inside it together. The largest
  number removes the limit. A limit below what is in use ends nothing, but the group cannot grow.
- `group_share` takes a number from 1 to 10000. A new group has 100, and a program without a group of
  its own counts as much.

| `resource` | Name | Counts |
|---|---|---|
| 0 | `RESOURCE_MEMORY` | bytes |
| 1 | `RESOURCE_PROGRAMS` | programs that run |
| 2 | `RESOURCE_CPU_TIME` | nanoseconds that all CPUs have worked, only for `group_usage` |
| 3 | `RESOURCE_RESERVED_TIME` | time that threads have reserved, in thousandths of a CPU. The limit of a new group is 0 |

## Time

| No. | Call | Needs | Result |
|---|---|---|---|
| 18 | `clock_read` () | | nanoseconds from about the start of the machine |
| 19 | `sleep_until` (`deadline`, `slack`) | | 0 |

The clock is the same for all programs and never goes back. It does not know the date.

`sleep_until` never ends early, and a deadline in the past ends it at once. `slack` allows the kernel
to be late by this many nanoseconds, so that deadlines close together share one interrupt.

## Values in memory

| No. | Call | Needs | Result |
|---|---|---|---|
| 31 | `address_wait` (`address`, `expected`, `deadline`, `slack`, `owner`) | | 0 |
| 32 | `address_wake` (`address`, `count`) | | how many threads it has woken |

`address_wait` sleeps if the 32-bit number at `address` equals `expected`, until somebody calls `address_wake`
for it. `address` has to be a multiple of 4. Look at the number again afterwards, since the wait can also end
without a reason. `deadline` and `slack` are those of `sleep_until`. The wait fails with `ERR_TIMED_OUT` if the
deadline comes first, and with `NO_DEADLINE`, the largest number, there is none.

`owner` is the number of the thread that has the lock which the caller waits for, or 0. Until the wait ends,
that thread is at least as urgent as the caller. It has to belong to the same program, otherwise nothing happens.

`address_wake` wakes up to `count` threads, those first that have waited longest. If the memory is shared, they
can belong to other programs.

## Random numbers

| No. | Call | Needs | Result |
|---|---|---|---|
| 28 | `random_fill` (`buffer`, `length`) | | 0 |

It fills up to 256 bytes that nobody can predict, good enough for keys. The kernel waits before it starts
the first program until it has collected enough noise, but not longer than two seconds. If that was not
enough, the call fails with `ERR_NOT_READY` until it is.

## Disks

| No. | Call | Needs | Result |
|---|---|---|---|
| 20 | `partition_open` (`disks`, `index`, `info`) | | the handle |
| 21 | `block_size` (`block`) | | the number of blocks, the bytes in each |

The partitions of all disks have the numbers 0, 1, 2 and so on. A program finds all of them by
counting up until `ERR_NOT_FOUND`. A number stays the same until the next start of the machine, so
remember the identifier of a partition and not its number.

`partition_open` writes this description to `info`:

| Offset | Size | Field | Content |
|---|---|---|---|
| 0 | 8 | `blocks` | the number of blocks |
| 8 | 4 | `block_size` | in bytes |
| 12 | 4 | `disk` | the number of the disk |
| 16 | 16 | `kind` | the GUID that says what the partition is for |
| 32 | 16 | `id` | the GUID of this partition |
| 48 | 4 | `name_length` | in bytes |
| 52 | 108 | `name` | in UTF-8 |

A GUID has the byte order of the partition table: its first three groups are little-endian. Reading
and writing happen through a [ring](rings.md).

## Rings

| No. | Call | Needs | Result |
|---|---|---|---|
| 9 | `ring_enter` (`ring`, `min_complete`, `deadline`, `slack`) | WRITE | the number of results that are ready |

The call takes the operations that the program has put into the ring and starts them. If fewer than
`min_complete` results are ready and an operation still runs, it sleeps until there are enough. It
fails with `ERR_INVALID_ARGUMENT` if the memory object is too small or does not contain a ring.

## Numbers

### Errors and exit codes

| Value | Name | Meaning |
|---|---|---|
| -1 | `ERR_INVALID_ARGUMENT` | a number or an object that does not fit the call, or an unknown call |
| -2 | `ERR_BAD_HANDLE` | no such handle |
| -3 | `ERR_ACCESS_DENIED` | a right is missing |
| -4 | `ERR_BAD_POINTER` | memory that the program may not use |
| -5 | `ERR_MESSAGE_TOO_LARGE` | a message that does not fit |
| -6 | `ERR_PEER_CLOSED` | the other end of the channel is gone |
| -7 | `ERR_NO_MEMORY` | no memory |
| -8 | `ERR_NO_SPACE` | a table or a queue is full |
| -9 | `ERR_UNSUPPORTED` | not possible with this object |
| -10 | `ERR_NOT_FOUND` | nothing has this name or number |
| -11 | `ERR_CANCELED` | the operation, the wait, the program or the group has been ended |
| -12 | `ERR_DEVICE` | the disk has failed, or something on it is damaged |
| -13 | `ERR_NOT_DIRECTORY` | a name in the middle of a path is no directory |
| -14 | `ERR_REVOKED` | the handle was lent, and the loan is over |
| -15 | `ERR_NOT_READY` | not enough noise for random numbers yet |
| -16 | `ERR_TIMED_OUT` | the deadline came first |
| -17 | `ERR_IN_USE` | somebody can still write to the memory |
| 0 | `EXIT_NORMAL` | the program ended by itself |
| 253 | `EXIT_KILLED` | another program ended it |
| 254 | `EXIT_FAULT` | it did something that the CPU refused |

### Rights

| Bit | Name | Value |
|---|---|---|
| 0 | `RIGHT_READ` | `0x01` |
| 1 | `RIGHT_WRITE` | `0x02` |
| 2 | `RIGHT_DUPLICATE` | `0x04` |
| 3 | `RIGHT_TRANSFER` | `0x08` |
| 4 | `RIGHT_MAP` | `0x10` |
| 5 | `RIGHT_WAIT` | `0x20` |
| 6 | `RIGHT_SIGNAL` | `0x40` |
| 7 | `RIGHT_EXECUTE` | `0x80` |
| 8 | `RIGHT_KILL` | `0x100` |

A handle is `(generation << 32) | place`. The first handles of a program have the generation 1.

### Limits

| Name | Value |
|---|---|
| `MAX_HANDLE_TABLE` | 4096 handles of a program |
| `MAX_INITIAL_HANDLES` | 8 handles for a new program |
| `MAX_MESSAGE_BYTES` | 256 bytes in a message |
| `MAX_THREADS` | 256 threads of a program |
| `MAX_RANDOM_BYTES` | 256 random bytes for one call |
| `MAX_MESSAGE_HANDLES` | 4 handles in a message |
| `MAX_CHANNEL_QUEUE` | 8 messages that wait at each end of a channel |
| `MAX_CHANNEL_NESTING` | 64 channels in a message, with those that wait in their queues |
| `MAX_GROUP_DEPTH` | 8 groups inside each other |
| `DEFAULT_GROUP_SHARE` | 100, the share of a new group |
| `MAX_GROUP_SHARE` | 10000, the largest share |
| `PRIORITY_LOW` | 0, a thread that can wait |
| `PRIORITY_NORMAL` | 1, the priority of a new program |
| `PRIORITY_HIGH` | 2, a thread that somebody waits for |
| `ALL_CPUS` | `0xffff_ffff`, for `thread_cpus` |
| `MIN_RESERVED` | 50000 ns, the shortest time that a thread can reserve |
| `MIN_PERIOD` | 500000 ns, the shortest period |
| `MAX_PERIOD` | 1000000000 ns, the longest period |
| `MAX_RESERVED` | 500 thousandths of each CPU for all threads together |
| `PARTITION_INFO_SIZE` | 160 bytes for the description of a partition |
| `MAX_PARTITION_NAME` | 108 bytes in the name of a partition |
| `MAX_PATH` | 1024 bytes in the path of a file |
| `USER_STACK_TOP` | `0x0010_0000`, the end of the stack |
| `USER_STACK_PAGES` | 16 pages of stack |
| `USER_MMAP_BASE` | `0x1000_0000`, the first address of a mapping |
| `USER_MMAP_END` | `0x40_0000_0000`, the end of the addresses for mappings |
