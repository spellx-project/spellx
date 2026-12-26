<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Handles, channels and user ABI

This document is the reference for the SpellX native user ABI. The constants
and ring helpers live in `framework/src/user_abi.rs`. The design decision is
recorded in `docs/rfc/0004-handles-ipc-and-user-mode.md`. The messages that the
display, input and shell channels carry are defined in `idl/` and described in
`docs/rfc/0005-interface-definition-language.md`.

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
| 8 | `RIGHT_KILL` | `0x100` |

`RIGHTS_MASK` is `0x1ff`. Allowed rights per object type:

| Object type | Allowed rights |
|---|---|
| Process | DUPLICATE, TRANSFER, WAIT, KILL |
| Group | READ, WRITE, DUPLICATE, TRANSFER, KILL |
| Thread | DUPLICATE, TRANSFER, WAIT |
| AddressSpace | DUPLICATE, TRANSFER, MAP |
| MemoryObject | READ, WRITE, DUPLICATE, TRANSFER, MAP, EXECUTE |
| ChannelEndpoint | READ, WRITE, DUPLICATE, TRANSFER |
| Event/Port | WAIT, SIGNAL, DUPLICATE, TRANSFER |
| Initramfs | READ, DUPLICATE, TRANSFER |
| Disks | READ, WRITE, DUPLICATE, TRANSFER |
| Block | READ, WRITE, DUPLICATE, TRANSFER |

A handle may hold a subset of its type's allowed rights. `handle_duplicate`
with a requested mask that is not a subset fails with `ERR_ACCESS_DENIED`.
Rights are never added after creation.

## Limits

| Limit | Value |
|---|---|
| `MAX_MESSAGE_BYTES` | 256 message bytes |
| `MAX_MESSAGE_HANDLES` | 4 handles per message |
| `MAX_CHANNEL_QUEUE` | 8 queued messages per channel |
| `MAX_CHANNEL_NESTING` | 64 channels that a message carries, with those in their queues |
| `MAX_HANDLE_TABLE` | 64 slots per process |
| `MAX_PROCESS_HANDLES` | 64 slots per process |
| `MAX_INITIAL_HANDLES` | 8 initial handles on `spawn` |
| `MAX_GROUP_DEPTH` | 8 groups inside each other |
| `MAX_GROUP_SHARE` | 10000, the largest share of a group |
| `DEFAULT_GROUP_SHARE` | 100, the share of a new group |
| `MAX_INITRAMFS_PATH` | 64 path bytes in `initramfs_open` |
| `RING_HEADER_SIZE` | 64 bytes |
| `RING_SUBMIT_CAPACITY` | 8 submission entries |
| `RING_SUBMIT_ENTRY_SIZE` | 48 bytes |
| `RING_COMPLETE_CAPACITY` | 8 completion entries |
| `RING_COMPLETE_ENTRY_SIZE` | 64 bytes |
| `RING_SUBMIT_OFFSET` | 64 bytes |
| `RING_COMPLETE_OFFSET` | 448 bytes |
| `RING_SIZE` | 960 bytes |
| `MAX_RING_PENDING` | 64 waiting ring operations per process |
| `PARTITION_INFO_SIZE` | 160 bytes |
| `MAX_PARTITION_NAME` | 108 bytes of UTF-8 |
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
`memory_map`. Mapping requires the MAP and READ rights on the handle, and WRITE
makes the mapping writable. A mapping is never executable.

## Address spaces and copy-then-validate

Every process has its own user page tables. User pages are mapped read-only,
read-write or read-execute, never write-execute. The kernel address space is
separate.

Every register of a process is its own, the floating-point registers and the
thread pointer (`TPIDR_EL0` or `tp`) included. A new process starts with zero in all of
them except the stack pointer and its argument.

System call arguments are never dereferenced as user pointers directly. The
kernel validates a requested user range against the pages of the caller's
address space, copies input buffers into kernel memory, and then validates the
contents. For outputs, the kernel validates the writable user pages before
copying results back. This avoids checking a pointer and then using user memory
that could have changed afterwards.

A copy holds the address space for its whole length. This matters when a message is
delivered to a process on another CPU, which can unmap the buffer or exit at any time:
the pages below a copy cannot be freed before it has ended.

The kernel copies through its own mapping of all memory and never uses a user
address itself. Where the CPU can enforce this, it does: with PAN on AArch64 and with
`sstatus.SUM` clear on RV64. A user fault, including a translation or permission fault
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
| 2 | `channel_write` | `channel`, `buffer`, `length`, `handles`, `handle_count` | bytes accepted | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_BAD_POINTER`, `ERR_MESSAGE_TOO_LARGE`, `ERR_PEER_CLOSED`, `ERR_NO_MEMORY`, `ERR_NO_SPACE`, `ERR_UNSUPPORTED` |
| 3 | `channel_read` | `channel`, `buffer`, `length`, `handles`, `max_handles` | first: bytes received, second: handle count | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_BAD_POINTER`, `ERR_MESSAGE_TOO_LARGE`, `ERR_PEER_CLOSED`, `ERR_NO_SPACE` |
| 4 | `handle_duplicate` | `handle`, `rights` | new handle | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_NO_SPACE` |
| 5 | `handle_close` | `handle` | 0 on success | `ERR_BAD_HANDLE` |
| 6 | `handle_rights` | `handle` | current rights mask | `ERR_BAD_HANDLE` |
| 7 | `memory_create` | `size` | MemoryObject handle | `ERR_INVALID_ARGUMENT`, `ERR_NO_MEMORY`, `ERR_NO_SPACE` |
| 8 | `memory_map` | `memory` | mapped user address | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_INVALID_ARGUMENT`, `ERR_NO_MEMORY`, `ERR_NO_SPACE` |
| 9 | `ring_enter` | `ring`, `min_complete` | available completion count | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_INVALID_ARGUMENT`, `ERR_NO_MEMORY`, `ERR_NO_SPACE` |
| 10 | `event_create` | none | Event handle | `ERR_NO_MEMORY`, `ERR_NO_SPACE` |
| 11 | `event_wait` | `event` | 0 on success | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED` |
| 12 | `event_signal` | `event` | 0 on success | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED` |
| 13 | `spawn` | `image`, `handles`, `handle_count`, `argument`, `group` | first result: Process handle, second result: pid | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_BAD_POINTER`, `ERR_INVALID_ARGUMENT`, `ERR_NO_MEMORY`, `ERR_NO_SPACE`, `ERR_CANCELED` |
| 14 | `process_wait` | `process` | exit code in 0..255 | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_INVALID_ARGUMENT` |
| 15 | `yield` | none | 0 | none |
| 16 | `memory_unmap` | `address` | 0 on success | `ERR_BAD_HANDLE`, `ERR_INVALID_ARGUMENT` |
| 17 | `initramfs_open` | `initramfs`, `path`, `length` | MemoryObject handle | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_BAD_POINTER`, `ERR_INVALID_ARGUMENT`, `ERR_NOT_FOUND`, `ERR_UNSUPPORTED`, `ERR_NO_MEMORY`, `ERR_NO_SPACE` |
| 18 | `clock_read` | none | the time in nanoseconds | none |
| 19 | `sleep_until` | `deadline`, `slack` | 0 when the time has come | none |
| 20 | `partition_open` | `disks`, `index`, `info` | Block handle | `ERR_BAD_HANDLE`, `ERR_INVALID_ARGUMENT`, `ERR_NOT_FOUND`, `ERR_BAD_POINTER`, `ERR_NO_MEMORY`, `ERR_NO_SPACE` |
| 21 | `block_size` | `block` | first: number of blocks, second: bytes in a block | `ERR_BAD_HANDLE` |
| 22 | `kill` | `target` | 0 | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED` |
| 23 | `group_create` | none | Group handle | `ERR_NO_MEMORY`, `ERR_NO_SPACE`, `ERR_CANCELED` |
| 24 | `group_limit` | `group`, `resource`, `limit` | 0 | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_INVALID_ARGUMENT` |
| 25 | `group_usage` | `group`, `resource` | how much is in use | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_INVALID_ARGUMENT` |
| 26 | `group_share` | `group`, `share` | 0 | `ERR_BAD_HANDLE`, `ERR_ACCESS_DENIED`, `ERR_INVALID_ARGUMENT` |

Details:

- `channel_write` accepts at most 256 bytes and 4 handles. The handles are
  listed through the `handles` pointer, and `handles` is not used when
  `handle_count` is 0. Each listed handle must have the TRANSFER right and is
  moved out of the sender on success. A channel cannot be put into a queue that lies inside
  the channel itself, directly or through others: `ERR_INVALID_ARGUMENT`. Nobody could read
  such a loop, and it would never go away.
- `channel_read` returns the received byte count in the first result and the
  received handle count in the second. The handles are placed in the caller's
  handle table and written to the `handles` output array when it is present.
- `handle_duplicate` succeeds only when `rights` is a subset of the source
  handle's rights and of the object type's allowed rights. A zero mask is
  rejected with `ERR_ACCESS_DENIED`.
- Programs cannot take the last 4 MiB of memory. `memory_create` and `spawn` fail
  with `ERR_NO_MEMORY` before that, and when half of this reserve is used, so does
  every call that makes the kernel keep more memory: `channel_create`,
  `channel_write`, `event_create`, `memory_map`, `ring_enter` and
  `initramfs_open`. Calls that read, wait or close keep working.
- `memory_create` accepts sizes from 1 byte to 16 MiB and allocates zeroed
  frames. `memory_map` maps the whole MemoryObject at the lowest free address and
  returns it. The page behind every mapping stays free, so running over its end
  faults. The mapping is read-write when the handle has
  READ and WRITE and read-only when it has READ alone. It never has execute
  permission. A MemoryObject opened from the initramfs cannot be mapped.
- `memory_unmap` takes the address that `memory_map` returned and removes the
  whole mapping. Before it returns, every online CPU has dropped its cached
  translations, so no other CPU can still reach the memory through this address
  space. If a CPU does not answer within one second, the call returns
  and the kernel keeps the memory allocated until that CPU has answered.
  The address can then be used by the next mapping. A channel read that still
  waits on a ring would write there, so finish it before unmapping its buffer.
- `initramfs_open` looks up a file in the initramfs. A leading `/` or `./` is
  ignored, and a path with a `..` component is not found. The returned handle has
  READ and EXECUTE and can be passed to `spawn` as the image.
- `ring_enter` consumes pending submissions, completes channel reads whose
  messages are available, and blocks while a submitted channel read has no
  message yet. It resumes with the number of completions currently available;
  `min_complete` is the caller's requested lower bound, and a ring never holds more
  than 8 completions, so a larger value means 8. The ring handle must
  carry `RIGHT_WRITE`, must refer to a MemoryObject backed by frames and at
  least `RING_SIZE` bytes, and must contain a valid header with `RING_MAGIC`
  and `RING_VERSION`; otherwise it fails with `ERR_INVALID_ARGUMENT`. Invalid
  ring handles, static memory objects and malformed rings are rejected without
  touching any other object or the rest of the submission/completion queue.
  `ERR_BAD_HANDLE` is returned for a stale handle, `ERR_ACCESS_DENIED` when
  the handle lacks `RIGHT_WRITE`, and `ERR_INVALID_ARGUMENT` when the handle
  names a non-memory object or the ring header is invalid.
- A write to the kernel log endpoint copies the bytes to the kernel log and
  returns the byte count. The log endpoint has no receive queue and rejects
  handle transfer with `ERR_UNSUPPORTED`.
- `spawn` creates a process with a fresh address space and a fresh handle table.
  The listed initial handles are moved out of the parent. The new process holds
  only those initial handles. The child exit status is observed with
  `process_wait`. `group` is 0 for the group of the caller or a Group handle with WRITE.
- `process_wait` returns the child exit status in the range 0..255. A process
  killed by a user fault reports `EXIT_FAULT`, 254, and one that another program ended
  reports `EXIT_KILLED`, 253. Errors are negative.
- `kill` ends the process that a handle with KILL names, or every process of a group and of
  the groups inside. The caller can be one of them. The call does not wait for the end, but
  the processes never go on with their programs. Ending something that has ended already
  succeeds.
- `group_create` creates a group inside that of the caller. After `kill`, a group stays ended,
  and `spawn` and `group_create` fail in it with `ERR_CANCELED`. Closing its handles ends
  nothing. RFC 0008 gives the reasons.
- `group_limit` limits what the programs of a group and of the groups inside use together:
  resource 0 is memory in bytes and 1 the number of programs that run. It needs KILL. The
  largest number means no limit. Calls that would use more memory then fail with
  `ERR_NO_MEMORY`, and `spawn` fails with `ERR_NO_SPACE` when there are too many programs. A
  limit below what is in use ends nothing. `group_usage` needs READ. RFC 0009 says what counts.
- `group_share` sets how much of a CPU a group gets compared with the groups and programs next
  to it, from 1 to 10000. A new group has 100, and a program counts as much. The call needs
  KILL. With resource 2, `group_usage` returns the nanoseconds that the CPUs have worked for a
  group. RFC 0010 says who gets the CPU next.
- `yield` gives up the CPU to another runnable process.
- `clock_read` returns nanoseconds from about the start of the machine, the same for all
  programs. The clock never goes back and knows nothing about the date.
- `sleep_until` waits for a point in time of this clock, never less, and at most about
  `slack` nanoseconds longer. The kernel serves deadlines that lie close together with one
  interrupt if their slack allows it. A deadline in the past ends the wait at once.

- `partition_open` opens a partition by its number and writes a description of it to
  `info`. The numbers of all disks together start at 0 without a gap, so a program finds every
  partition by counting up to the first `ERR_NOT_FOUND`. The number of a partition stays the
  same until the next start. After that it may differ, so remember the identifier instead.
  The new handle has the rights of the `disks` handle, without WRITE if the disk is
  read-only.

The description of a partition:

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | `blocks` |
| 8 | 4 | `block_size` in bytes |
| 12 | 4 | `disk`, the number of the disk |
| 16 | 16 | `kind`, the GUID that says what the partition is for |
| 32 | 16 | `id`, the GUID of this partition alone |
| 48 | 4 | `name_length` in bytes |
| 52 | 108 | `name` in UTF-8 |

A GUID has the byte order of the partition table: the first three groups are
little-endian.

## Ring ABI

A ring is a 960-byte structure in user memory, created as a MemoryObject,
mapped writable and shared with the kernel. The MemoryObject must be backed by
allocated frames; a static memory object is rejected by `ring_enter`. It has a
64-byte header, 8 submission entries of 48 bytes starting at offset 64, and 8
completion entries of 64 bytes starting at offset 448. All values are little
endian.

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

The kernel writes `submit_head`, `complete_tail` and the completion entries, and the
program writes everything else. The kernel works on a copy of the ring, so a
program that changes it during `ring_enter` affects only itself. A header with
more pending entries than the ring has slots is malformed.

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

Defined opcodes:

| Opcode | Name | Operation |
|---|---|---|
| 1 | `RING_OP_CHANNEL_READ` | Read one message from the channel into the user buffer and post a completion |
| 2 | `RING_OP_CHANNEL_WRITE` | Copy the user buffer and optional handles and write them to the channel, then post a completion |
| 3 | `RING_OP_WAIT_UNTIL` | Complete when the clock has reached the deadline in `buffer`, with the slack in `length` as for `sleep_until` |
| 4 | `RING_OP_EVENT_WAIT` | Complete when it has taken a signal of the event in `channel`, which needs `RIGHT_WAIT` |
| 5 | `RING_OP_PROCESS_WAIT` | Complete after the process in `channel` has ended, with the exit code in `length`. Needs `RIGHT_WAIT` |
| 6 | `RING_OP_CANCEL` | End the waiting operation of this ring whose `id` is in `buffer` |
| 7 | `RING_OP_BLOCK_READ` | Read from a partition into a memory object |
| 8 | `RING_OP_BLOCK_WRITE` | Write from a memory object to a partition |
| 9 | `RING_OP_BLOCK_FLUSH` | Make every write of the disk that has completed durable |

For `RING_OP_CHANNEL_READ`, `channel` is the receiving endpoint handle,
`buffer` points to the writable user buffer and `length` is its length;
`flags` and `reserved` are unused. The read completes immediately with
`status = 0`, `length` bytes received and any handles moved into the caller's
table when a message is available. If the channel queue is empty the read
stays pending until a message arrives or the peer closes; a closed peer
completes the read with `ERR_PEER_CLOSED`.

For `RING_OP_CHANNEL_WRITE`, `channel` is the sending endpoint handle,
`buffer` points to readable user bytes, `length` is the byte count, `flags`
is the number of handles (`0..4`) and `reserved` is the user address of a
handle array of that many 64-bit handles. Each handle must carry
`RIGHT_TRANSFER`; successful writes move the handles out of the caller's table
into the channel message. A write completion has `status = 0` and `length`
bytes accepted, and carries no handles.

For `RING_OP_BLOCK_READ` and `RING_OP_BLOCK_WRITE`, `channel` is the Block handle, `buffer`
the handle of a MemoryObject, `flags` the offset in this object, `reserved` the position in
the partition and `length` the number of bytes. All three numbers are multiples of the block
size, and `length` is not zero. A read needs READ for the partition and WRITE for the memory
object, and a write the reverse. On success, `length` holds the number of bytes. The memory
object does not have to be mapped, and the program may close both handles before the
operation has ended. The operations of a ring may reach the disk in any order.

A completed write is visible to every later read, but it survives a power cut only after a
`RING_OP_BLOCK_FLUSH`. That operation has the Block handle in `channel` and needs WRITE. It
covers the writes that had completed when it was submitted, and those of all partitions of the
disk. When a process ends, writes that it has submitted may still reach the disk.

A disk operation cannot be cancelled, because the disk may use the memory until it has
finished. A `RING_OP_CANCEL` for one completes with `ERR_UNSUPPORTED`. Numbers that are not
multiples of the block size or lead outside the partition or the memory object complete with
`ERR_INVALID_ARGUMENT`. When the disk reports an error or stops working, the operation
completes with `ERR_DEVICE`, and the contents of the memory or of the blocks are undefined.

A cancelled operation completes with `ERR_CANCELED`, or with its result when that arrives at
the same moment, and the cancelling one completes with 0. When no such operation waits, the
cancelling one completes with `ERR_NOT_FOUND`. A read with a time limit is a read and a
`RING_OP_WAIT_UNTIL` in one ring: whichever ends second is cancelled.

Submissions are consumed in ring order, at most 8 in one call. An operation that would
be the 65th to wait in one process completes with `ERR_NO_SPACE`.

Invalid or unsupported entries still produce one error completion with the
submission's `id` and do not stop later entries from being processed. Unknown
opcodes complete with `ERR_UNSUPPORTED`; a channel handle that is stale or of
the wrong type completes with `ERR_BAD_HANDLE`; a handle without the required
read, write or transfer right completes with `ERR_ACCESS_DENIED`; a bad user
buffer or handle array completes with `ERR_BAD_POINTER`; an oversized write
buffer or handle count completes with `ERR_MESSAGE_TOO_LARGE`; duplicate or
malformed handle lists complete with `ERR_INVALID_ARGUMENT`; a closed peer
completes with `ERR_PEER_CLOSED`; and a full channel queue or insufficient
handle slots completes with `ERR_NO_SPACE`. A malformed ring header or
version is rejected by `ring_enter` with `ERR_INVALID_ARGUMENT` instead of
posting a completion.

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
received from the channel. Channel read completions move those handles into
the caller's table and report them here; channel write completions do not
carry handles. The `id` field matches the submission that produced the
completion, which lets callers correlate asynchronous results.

### Pending, out-of-order and full rings

`ring_enter` consumes queued submissions in order. A channel read whose message
is not available yet is recorded as pending for the calling process and does
not block the consumption of later submissions. When a message later arrives
on that channel, the pending read is retried and its completion is posted with
the original submission `id`. Therefore a later write submission can complete
before an earlier pending read, and completions may be returned out of
submission order. The other operations that wait behave the same, so one ring can wait for
messages, events, exits and a deadline together. What still waits when the process dies is
discarded.

The completion ring holds at most 8 unread completions. If the user has not
popped completions and the completion ring is full (`ring_free_completions`
returns 0), the kernel stops consuming submissions before taking the next one,
leaving it at `submit_head`, and returns the currently available completion
count. The submission becomes processable again after the user pops
completions with `ring_pop_completion` and calls `ring_enter` again. This is
backpressure: a full completion ring never overwrites or drops an unconsumed
completion.

An operation can also finish while the completion ring is full. The kernel then keeps
the result and posts it on a later `ring_enter`, once the program has made room.

If `min_complete` is greater than the number of available completions and the
process still has pending submissions for the ring, `ring_enter` blocks until
enough completions are available, then returns the available count. Without
pending submissions it returns the available count immediately.

### Ring helpers and runtime API

The public ring ABI in `framework/src/user_abi.rs` provides `ring_init`,
`ring_push_submission`, `ring_take_submission`, `ring_push_completion`,
`ring_pop_completion`, `ring_available_completions` and
`ring_free_completions`, together with `RingHeader`, `Submission`,
`Completion` and `Completion::EMPTY`. `ring_free_completions` returns the
number of free completion slots or `None` for an invalid header. The userspace
runtime wraps these in `Ring::new`, `Ring::init`, `Ring::push_read`,
`Ring::push_wait_until`, `Ring::push_event_wait`, `Ring::push_process_wait`,
`Ring::push_cancel`, `Ring::push_block_read`, `Ring::push_block_write`,
`Ring::push_block_flush`, `Ring::push_write` (setting `flags` to the handle count and `reserved` to the
handle array address), `Ring::push_raw`, `Ring::enter` and
`Ring::pop_completion`.

## Initial handles of init

The kernel starts `/init` from the initramfs with these handles:

| Slot | Object | Rights | Interface |
|---|---|---|---|
| 0 | kernel log channel | WRITE, DUPLICATE, TRANSFER | text, or `ConsoleShell` events |
| 1 | initramfs | READ | `initramfs_open` |
| 2 | display channel | READ, WRITE, DUPLICATE, TRANSFER | `Display` |
| 3 | input channel | READ, DUPLICATE, TRANSFER | `Input` |
| 4 | all disks | READ, WRITE, DUPLICATE, TRANSFER | `partition_open` |

`init` starts the console shell with duplicates of the log, display and input
handles in slots 0, 1 and 2. It waits for the shell and starts it again after a
crash, at most three times. The display and input services run in the kernel, and
a process without these handles can reach neither.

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
| -10 | `ERR_NOT_FOUND` |
| -11 | `ERR_CANCELED` |
| -12 | `ERR_DEVICE` |
| 0 | `EXIT_NORMAL` |
| 253 | `EXIT_KILLED` |
| 254 | `EXIT_FAULT` |

`exit` and `process_wait` use exit codes 0..255. A process killed by a user fault reports
254, and one that another program ended reports 253.

## Current status

The framework provides the constants and ring helpers in
`framework/src/user_abi.rs`, the generation-checked slab and the W^X user
paging primitives. The kernel implements per-process handle tables, typed
objects and rights, channels with moved handles, events, memory objects,
`spawn` and `process_wait`, ring submissions and completions for channel read
and write operations including moved handles, pending out-of-order completions
and full-ring backpressure, EL0/U-mode system call entry, separate user page tables and
user-fault process kill with a single log line. Display and input reach a process
only through its handles. There are no file descriptors, no fork, no signals, no
demand paging and no direct device access from userspace.
