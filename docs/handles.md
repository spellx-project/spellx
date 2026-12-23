<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Handles, channels and user ABI

This document is the reference for the SpellX native user ABI. The constants
and ring helpers live in `framework/src/user_abi.rs`. The design decision is
recorded in `docs/rfc/0004-handles-ipc-and-user-mode.md`.

## Handle model

Each process owns a handle table of 64 slots. A handle is an opaque 64-bit
value. The low 32 bits hold the slot index and the high 32 bits hold the slot
generation:

```
handle = (generation << 32) | slot
```

Slots come from a generation-checked slab. When a slot is freed and reused its
generation changes, so an old handle fails with `ERR_BAD_HANDLE`. A handle
names exactly one typed object and carries the rights granted to the holder.
Handles are per process and have no meaning in another process.

The initial handles of a process are slots `0..count` with generation 1, as
produced by `initial_handle(slot)`:

```
initial_handle(slot) = (1 << 32) | slot
```

A process holds only the handles given to it. There is no global name lookup
and no ambient authority. `handle_duplicate` creates another handle to the same
object, and rights can only be reduced, never added. `handle_close` releases a
slot. A handle moves when it is listed in `channel_write` or passed to `spawn`:
the source slot is invalidated and the receiver gets a new handle to the same
object. The kernel log channel is a ChannelEndpoint with WRITE right, placed
among a process's initial handles when it is granted.

## Object types and rights

Rights bits:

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

`RIGHTS_MASK` is `0xff`. Allowed rights per object type:

| Object type | Allowed rights |
|---|---|
| Process | DUPLICATE, TRANSFER, WAIT |
| Thread | DUPLICATE, TRANSFER, WAIT |
| AddressSpace | DUPLICATE, TRANSFER, MAP |
| MemoryObject | READ, WRITE, DUPLICATE, TRANSFER, MAP, EXECUTE |
| ChannelEndpoint | READ, WRITE, DUPLICATE, TRANSFER |
| Event/Port | WAIT, SIGNAL, DUPLICATE, TRANSFER |

A handle may hold a subset of its type's allowed rights. `handle_duplicate`
with a requested mask that is not a subset fails with `ERR_ACCESS_DENIED`.
Rights are never added after creation.

## Limits

| Limit | Value |
|---|---|
| `MAX_MESSAGE_BYTES` | 256 message bytes |
| `MAX_MESSAGE_HANDLES` | 4 handles per message |
| `MAX_CHANNEL_QUEUE` | 8 queued messages per channel |
| `MAX_HANDLE_TABLE` | 64 slots per process |
| `MAX_PROCESS_HANDLES` | 64 slots per process |
| `MAX_INITIAL_HANDLES` | 8 initial handles on `spawn` |
| `RING_HEADER_SIZE` | 64 bytes |
| `RING_SUBMIT_CAPACITY` | 8 submission entries |
| `RING_SUBMIT_ENTRY_SIZE` | 48 bytes |
| `RING_COMPLETE_CAPACITY` | 8 completion entries |
| `RING_COMPLETE_ENTRY_SIZE` | 64 bytes |
| `RING_SUBMIT_OFFSET` | 64 bytes |
| `RING_COMPLETE_OFFSET` | 448 bytes |
| `RING_SIZE` | 960 bytes |
| `USER_STACK_TOP` | `0x0010_0000` |
| `USER_STACK_PAGES` | 16 pages (64 KiB) |
| `USER_MMAP_BASE` | `0x1000_0000` |

## Channel, event and memory objects

A ChannelEndpoint carries a message of up to 256 bytes and up to 4 moved
handles. Each endpoint has a queue of up to 8 messages. `channel_create`
returns two endpoints for one channel. A write fails with `ERR_NO_SPACE` when
the peer queue is full and with `ERR_PEER_CLOSED` when the peer endpoint is
closed. `channel_read` returns the byte count and the number of handles
received, then copies the handles into the caller's handle table. Handles that
were written are moved: the sender's handles are closed and no longer usable.

An Event/Port object can be awaited with `event_wait` and signalled with
`event_signal`. Waiting blocks until the event is signalled. A MemoryObject is
created with `memory_create` and mapped into the caller address space with
`memory_map`. Mapping requires the MAP right on the handle and a compatible
right in the protection bitmask. Mappings never combine write and execute,
giving W^X.

## Address spaces and copy-then-validate

Every process has its own user page tables. User pages are mapped read-only,
read-write, read-execute or device, never write-execute. The kernel address
space is separate.

System call arguments are never dereferenced as user pointers directly. The
kernel validates a requested user range against the pages of the caller's
address space, copies input buffers into kernel memory, and then validates the
contents. For outputs, the kernel validates the writable user pages before
copying results back. This avoids checking a pointer and then using user memory
that could have changed afterwards.

On AArch64 the kernel runs with TTBR0 cleared because ARMv8.0 has no PAN, so
user pages are never accessed through user virtual addresses from EL1. On RV64
the kernel keeps `sstatus.SUM` and `sstatus.MXR` clear and copies through the
S-mode direct map. A user fault, including a translation or permission fault
on a user page, kills the faulting process, logs one line and returns control
to the kernel. The kernel does not panic and keeps running.

## System call convention

AArch64 EL0 enters with the system call number in `x8`, arguments in
`x0`..`x5`, and results in `x0` and `x1`. RV64 U-mode enters with the number
in `a7`, arguments in `a0`..`a5`, and results in `a0` and `a1`. A negative
result in the first return register is an error. A syscall that does not use
the second return register sets it to 0.

| Number | Name | Arguments | Returns | Errors |
|---|---|---|---|---|
| 0 | `exit` | `code`: exit status (low 8 bits) | does not return | none |
| 1 | `channel_create` | none | first result: first endpoint handle, second result: second endpoint handle | `ERR_NO_MEMORY`, `ERR_NO_SPACE` |
| 2 | `channel_write` | `channel`, `buffer`, `length`, `handles`, `handle_count` | bytes accepted | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_BAD_POINTER`, `ERR_MESSAGE_TOO_LARGE`, `ERR_PEER_CLOSED`, `ERR_NO_SPACE`, `ERR_UNSUPPORTED` |
| 3 | `channel_read` | `channel`, `buffer`, `length`, `handles`, `max_handles` | first: bytes received, second: handle count | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_BAD_POINTER`, `ERR_MESSAGE_TOO_LARGE`, `ERR_PEER_CLOSED`, `ERR_NO_SPACE` |
| 4 | `handle_duplicate` | `handle`, `rights` | new handle | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_NO_SPACE` |
| 5 | `handle_close` | `handle` | 0 on success | `ERR_BAD_HANDLE` |
| 6 | `handle_rights` | `handle` | current rights mask | `ERR_BAD_HANDLE` |
| 7 | `memory_create` | `size` | MemoryObject handle | `ERR_INVALID_ARGUMENT`, `ERR_NO_MEMORY`, `ERR_NO_SPACE` |
| 8 | `memory_map` | `memory` | mapped user address | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_INVALID_ARGUMENT`, `ERR_NO_SPACE` |
| 9 | `ring_enter` | `ring`, `min_complete` | available completion count | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_INVALID_ARGUMENT`, `ERR_NO_SPACE` |
| 10 | `event_create` | none | Event handle | `ERR_NO_MEMORY`, `ERR_NO_SPACE` |
| 11 | `event_wait` | `event` | 0 on success | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED` |
| 12 | `event_signal` | `event` | 0 on success | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED` |
| 13 | `spawn` | `image`, `handles`, `handle_count`, `argument` | first result: Process handle, second result: pid | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_BAD_POINTER`, `ERR_INVALID_ARGUMENT`, `ERR_NO_MEMORY`, `ERR_NO_SPACE` |
| 14 | `process_wait` | `process` | exit code in 0..255 | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_INVALID_ARGUMENT` |
| 15 | `yield` | none | 0 | none |

Details:

- `channel_write` accepts at most 256 bytes and 4 handles. The handles are
  listed through the `handles` pointer, and `handles` is not used when
  `handle_count` is 0. Each listed handle must have the TRANSFER right and is
  moved out of the sender on success.
- `channel_read` returns the received byte count in the first result and the
  received handle count in the second. The handles are placed in the caller's
  handle table and written to the `handles` output array when it is present.
- `handle_duplicate` succeeds only when `rights` is a subset of the source
  handle's rights and of the object type's allowed rights. A zero mask is
  rejected with `ERR_ACCESS_DENIED`.
- `memory_create` accepts sizes from 1 byte to 1 MiB and allocates zeroed
  frames. `memory_map` maps the whole MemoryObject read-write at the next user
  mapping address and returns that address. The mapping never has execute
  permission.
- `ring_enter` consumes pending submissions, completes channel reads whose
  messages are available, and blocks while a submitted channel read has no
  message yet. It resumes with the number of completions currently available;
  `min_complete` is the caller's requested lower bound.
- A write to the kernel log endpoint copies the bytes to the kernel log and
  returns the byte count. The log endpoint has no receive queue and rejects
  handle transfer with `ERR_UNSUPPORTED`.
- `spawn` creates a process with a fresh address space and a fresh handle table.
  The listed initial handles are moved out of the parent. The new process holds
  only those initial handles. The child exit status is observed with
  `process_wait`.
- `process_wait` returns the child exit status in the range 0..255. A process
  killed by a user fault reports `EXIT_FAULT`, 254. Errors are negative.
- `yield` gives up the CPU to another runnable process.

## Ring ABI

A ring is a 960-byte structure in user memory, mapped writable and shared with
the kernel. It has a 64-byte header, 8 submission entries of 48 bytes starting
at offset 64, and 8 completion entries of 64 bytes starting at offset 448. All
values are little endian.

Ring header fields:

| Offset | Size | Field |
|---|---|---|
| 0 | 4 | `magic`, `RING_MAGIC` = `0x5358_5247` |
| 4 | 4 | `version`, `RING_VERSION` = 1 |
| 8 | 4 | `submit_head` |
| 12 | 4 | `submit_tail` |
| 16 | 4 | `complete_head` |
| 20 | 4 | `complete_tail` |
| 24 | 4 | `flags` |
| 28 | 4 | `reserved` |

The remaining 32 bytes of the 64-byte header are reserved. Head and tail values
are wrapping 32-bit counters. A counter indexes a slot modulo the ring
capacity. Producers fill the slot at their tail and increment the tail.
Consumers read the slot at their head and increment the head. The number of
pending entries is the tail minus the head.

Submission entry at `RING_SUBMIT_OFFSET + (index % 8) * 48`:

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | `id` |
| 8 | 4 | `opcode` |
| 12 | 4 | `flags` |
| 16 | 8 | `channel` handle |
| 24 | 8 | `buffer` user address |
| 32 | 8 | `length` |
| 40 | 8 | `reserved` |

The only defined opcode is `RING_OP_CHANNEL_READ` = 1. It reads from the
channel handle into the user buffer and posts a completion.

Completion entry at `RING_COMPLETE_OFFSET + (index % 8) * 64`:

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | `id` matching the submission |
| 8 | 8 | `status` signed result |
| 16 | 8 | `length` bytes received |
| 24 | 4 | `handle_count` |
| 28 | 4 | `reserved` |
| 32 | 8 | `handles[0]` |
| 40 | 8 | `handles[1]` |
| 48 | 8 | `handles[2]` |
| 56 | 8 | `handles[3]` |

A completion reports the submission result in `status` and up to 4 handles
received from the channel. The channel read completion path moves those
handles into the caller's table and reports them here. `ring_enter` consumes
submissions and blocks while an asynchronous channel read is waiting for a
peer message.

## Error and exit codes

| Value | Name |
|---|---|
| -1 | `ERR_INVALID_ARGUMENT` |
| -2 | `ERR_BAD_HANDLE` |
| -3 | `ERR_ACCESS_DENIED` |
| -4 | `ERR_BAD_POINTER` |
| -5 | `ERR_MESSAGE_TOO_LARGE` |
| -6 | `ERR_PEER_CLOSED` |
| -7 | `ERR_NO_MEMORY` |
| -8 | `ERR_NO_SPACE` |
| -9 | `ERR_UNSUPPORTED` |
| 0 | `EXIT_NORMAL` |
| 254 | `EXIT_FAULT` |

`exit` and `process_wait` use exit codes 0..255. A process killed by a user
fault reports 254.

## Current status

Once this change is merged, the framework provides the constants and ring
helpers in `framework/src/user_abi.rs`, the generation-checked slab and the
W^X user paging primitives. The kernel implements per-process handle tables,
typed objects and rights, channels with moved handles, events, memory objects,
`spawn` and `process_wait`, ring submission and completion for channel reads,
EL0/U-mode system call entry, separate user page tables and user-fault process
kill with a single log line. There are no file descriptors, no fork, no
signals, no demand paging and no device access from userspace.
