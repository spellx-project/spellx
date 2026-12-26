<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Rings

A ring lets a program start many operations and wait for whichever ends first. It is a piece of
memory that the program shares with the kernel. The program writes down what it wants, one call hands
all of it over, and the results appear in the same memory.

Use one to wait for several things at once, to put a time limit on something, and to read and write
partitions, which is only possible this way.

## Using one

`Ring` in the runtime for programs does the work. In outline, this waits for a message, but not
longer than a second:

```text
const MESSAGE: u64 = 1;
const TIMEOUT: u64 = 2;

let mut ring = Ring::create(8)?;
ring.push_read(MESSAGE, channel, buffer_address, buffer_length);
ring.push_wait_until(TIMEOUT, runtime::clock_read() + 1_000_000_000, 0);
ring.enter(1)?;
while let Some(result) = ring.pop_completion() {
    match result.id {
        MESSAGE => { /* result.length bytes are in the buffer */ }
        TIMEOUT => { /* nobody has written */ }
        _ => {}
    }
}
```

Whichever of the two ends second is still in the ring. Cancel it with `push_cancel`, or let it go on
and use its result later.

The numbers in `id` belong to the program. The kernel copies them into the results, so that the
program knows which operation has ended. Results come in the order in which things happen and not in
that of the operations.

`create` takes the number of operations that the ring has room for, a power of two from 8 to 256. A
small ring is enough for a few channels. A larger one saves calls when a program starts many
operations at a time.

## Operations

| Number | Name | What it does | Needs |
|---|---|---|---|
| 1 | `RING_OP_CHANNEL_READ` | waits for a message and receives it | READ |
| 2 | `RING_OP_CHANNEL_WRITE` | sends a message | WRITE |
| 3 | `RING_OP_WAIT_UNTIL` | waits for a point in time | |
| 4 | `RING_OP_EVENT_WAIT` | waits for a signal and takes it | WAIT |
| 5 | `RING_OP_PROCESS_WAIT` | waits for the end of a process | WAIT |
| 6 | `RING_OP_CANCEL` | ends another operation of this ring | |
| 7 | `RING_OP_BLOCK_READ` | reads from a partition into a memory object | READ, and WRITE for the memory |
| 8 | `RING_OP_BLOCK_WRITE` | writes from a memory object to a partition | WRITE, and READ for the memory |
| 9 | `RING_OP_BLOCK_FLUSH` | makes completed writes durable | WRITE |

Each operation has the same fields, and most of them use only some. What is not listed is ignored:

| Operation | `channel` | `buffer` | `length` | `flags` | `reserved` |
|---|---|---|---|---|---|
| channel read | the channel | address for the bytes | room there | | |
| channel write | the channel | address of the bytes | how many | number of handles | address of the handles |
| wait until | | the deadline | the slack | | |
| event wait | the event | | | | |
| process wait | the process | | | | |
| cancel | | `id` of the operation | | | |
| block read, write | the partition | handle of the memory | bytes | offset in the memory | position in the partition |
| block flush | the partition | | | | |

The results use `status` for an error or 0, and `length` for the number of bytes or the exit code.
Handles that came with a message are in `handles`. The errors are those of the system calls with the
same purpose. An operation with a mistake in it ends with an error of its own and does not affect the
others.

### Cancelling

A cancelled operation still has a result: `ERR_CANCELED`, or the real one if that came at the same
moment. A program therefore never has to guess whether a message was taken. The operation that
cancels ends with 0, or with `ERR_NOT_FOUND` if the other one was no longer waiting.

Operations on a partition cannot be cancelled, because the disk may use the memory until it has
finished. Trying ends with `ERR_UNSUPPORTED`.

### Partitions

- Offset, position and length are multiples of the block size, and the length is not 0. Anything else,
  or a range that leaves the partition or the memory, ends with `ERR_INVALID_ARGUMENT`.
- The memory does not have to be mapped. The handles may be closed before the operation has ended.
- The disk can do several operations in any order. If one has to come before another, wait for it.
- A write that has ended can be read back at once, but it survives a power cut only after a flush. A
  flush covers the writes that had ended when it was started, on all partitions of the disk.
- `ERR_DEVICE` means that the disk has failed. What the memory or the blocks then contain is not
  defined.
- When a program ends, writes that it has started may still reach the disk.

## When the ring is full

A ring for 8 operations holds 8 that the kernel has not taken yet, and 8 results that the program has
not read yet. The same goes for the other sizes.

- `push_...` returns false when there is no room for another operation. Call `enter` first.
- When there is no room for another result, the kernel takes no more operations. It keeps results
  that arrive later and puts them into the ring at the next `enter`. Nothing is lost.
- A program can have `MAX_RING_WAITING` operations that wait, in all its rings together. One more ends
  at once with `ERR_NO_SPACE`. It ends with `ERR_NO_MEMORY` if the group has no memory left for it.

`enter(n)` sleeps until at least `n` results are ready, and `n` is never counted as more than the ring
has room for. It
returns at once if nothing in this ring is still going on.

## Layout

A ring is a memory object, created with `memory_create`. The operations follow the header, and the
results follow the operations. With 8 entries, that is 960 bytes, and `ring_size` computes it for any
number. All values are little-endian.

| Name | Value |
|---|---|
| `RING_MAGIC` | `0x5358_5247` |
| `RING_VERSION` | 2 |
| `RING_MIN_ENTRIES` | 8 |
| `RING_MAX_ENTRIES` | 256 |
| `RING_SUBMIT_OFFSET` | 64, where the operations begin |
| `RING_SUBMIT_ENTRY_SIZE` | 48 bytes |
| `RING_COMPLETE_ENTRY_SIZE` | 64 bytes |
| `MAX_RING_WAITING` | 1024 operations |

The header:

| Offset | Size | Field | Written by |
|---|---|---|---|
| 0 | 4 | `magic` | the program |
| 4 | 4 | `version` | the program |
| 8 | 4 | `submit_head` | the kernel, when it has taken an operation |
| 12 | 4 | `submit_tail` | the program, when it has added one |
| 16 | 4 | `complete_head` | the program, when it has read a result |
| 20 | 4 | `complete_tail` | the kernel, when it has added one |
| 24 | 4 | `entries` | the program: how many operations there is room for, and how many results |
| 28 | 36 | reserved | nobody, zero |

The four counters only grow and start again at 0 after 32 bits. Counter modulo `entries` is the place in
the ring, and tail minus head is the number of entries in use. Write an entry before the counter that
covers it, with a release fence in between, and read it after the counter, with an acquire fence.

An operation:

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | `id` |
| 8 | 4 | `opcode` |
| 12 | 4 | `flags` |
| 16 | 8 | `channel` |
| 24 | 8 | `buffer` |
| 32 | 8 | `length` |
| 40 | 8 | `reserved` |

A result:

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | `id` |
| 8 | 8 | `status` |
| 16 | 8 | `length` |
| 24 | 4 | `handle_count` |
| 28 | 4 | reserved |
| 32 | 32 | `handles`, four of 8 bytes |

The kernel reads the header and each entry once and checks them. A program that changes the ring during
a call can confuse only itself.
