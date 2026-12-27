<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Rings

A ring lets a program start many operations and wait for whichever ends first. It is a piece of
memory that the program shares with the kernel. The program writes down what it wants, one call hands
all of it over, and the results appear in the same memory.

Use one to wait for several things at once, to put a time limit on something, and to work with
partitions and files, which is only possible this way.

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
and use its result later. If the limit is for all operations together, `enter_until` is simpler and leaves nothing behind.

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
| 5 | `RING_OP_PROCESS_WAIT` | waits for the end of a process or a thread | WAIT |
| 6 | `RING_OP_CANCEL` | ends another operation of this ring | |
| 7 | `RING_OP_BLOCK_READ` | reads from a partition into a memory object | READ, and WRITE for the memory |
| 8 | `RING_OP_BLOCK_WRITE` | writes from a memory object to a partition | WRITE, and READ for the memory |
| 9 | `RING_OP_BLOCK_FLUSH` | makes completed writes durable | WRITE |
| 10 | `RING_OP_FILE_SYSTEM_OPEN` | opens the root directory of the file system on a partition | READ |
| 11 | `RING_OP_OPEN` | opens a file or a directory below a directory | READ |
| 12 | `RING_OP_FILE_READ` | reads from a file into a memory object | READ, and WRITE for the memory |
| 13 | `RING_OP_FILE_LOAD` | makes a memory object with a whole file | READ or EXECUTE |
| 14 | `RING_OP_DIRECTORY_READ` | writes the names in a directory into a memory object | READ, and WRITE for the memory |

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
| file system open | the partition | 0, or address of an `ImageRoot` | 0, or its size | rights for the new handle | |
| open | the directory | address of the path | its length | rights for the new handle | |
| file read | the file | handle of the memory | bytes | offset in the memory | position in the file |
| file load | the file | | | | |
| directory read | the directory | handle of the memory | bytes | offset in the memory | 0, or `next` of an entry |

The results use `status` for an error or 0, and `length` for the number of bytes, the size of what was
opened or the exit code. Handles that came with a message are in `handles`, and so is the one for
something that was opened. The errors are those of the system calls with the
same purpose. An operation with a mistake in it ends with an error of its own and does not affect the
others.

### Cancelling

A cancelled operation still has a result: `ERR_CANCELED`, or the real one if that came at the same
moment. A program therefore never has to guess whether a message was taken. The operation that
cancels ends with 0, or with `ERR_NOT_FOUND` if the other one was no longer waiting.

Operations on partitions and files cannot be cancelled, because the kernel may use the memory until it
has finished. Trying ends with `ERR_UNSUPPORTED`.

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

### Files and directories

`FILE_SYSTEM_OPEN` gives the first directory, and everything else is opened from there:

```text
ring.push_file_system_open(0, partition, READ | EXECUTE);
let root = /* handles[0] of the result */;
ring.push_open(0, root, b"programs/editor", EXECUTE);
let file = /* handles[0] of the result */;
ring.push_file_load(0, file);
let image = /* handles[0] of the result */;
runtime::spawn(image, &[], 0)?;
```

- A path goes down from the directory, with `/` between the names and at most `MAX_PATH` bytes. One with
  the name `.` or `..`, or with no name at all, ends with `ERR_INVALID_ARGUMENT`. So a directory is all
  that a program can reach with its handle.
- The new handle has the rights in `flags`. More than the old one has ends with `ERR_ACCESS_DENIED`. The
  owner and the permissions that the image stores for a file have no meaning here.
- `kind` in the result says what was opened. Symbolic links are not followed: the last name of a path can
  be one, and `FILE_READ` then gives the path that it stands for. Anything else on the way that is no
  directory ends with `ERR_NOT_DIRECTORY`.
- Position, offset and length of a `FILE_READ` can be any numbers. It reads less at the end of the file,
  and nothing behind it.
- `FILE_LOAD` gives a memory object with the rights of the file, and MAP if READ is among them. Nobody can
  write to it, so it can be started if the file has EXECUTE. It holds at most 16 MiB, and a larger file
  ends with `ERR_NO_SPACE`.
- `DIRECTORY_READ` writes as many entries as have room, sorted by the bytes of their names. The `next` of
  the last one is the position for the next operation, and a result with a `length` of 0 means that
  nothing is left. If not even one entry has room, it ends with `ERR_NO_SPACE`. An entry with the longest
  name takes 272 bytes.
- The kernel knows EROFS and nothing else yet, and every file is read-only. `ERR_UNSUPPORTED` stands for
  another file system, and `ERR_DEVICE` also for a damaged one.

With an `ImageRoot`, the kernel checks everything that it reads against a hash tree in the format of
dm-verity. A single changed bit then ends with `ERR_DEVICE`. The root has to come from somewhere that
is trusted, not from the same disk.

### Lent handles

An operation that waits with a handle that was [lent](programs.md#lending) ends with `ERR_REVOKED` when the
loan is over. One that a disk already works on ends as usual.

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
returns at once if nothing in this ring is still going on. `enter_until` fails with `ERR_TIMED_OUT` if fewer results are
ready at its deadline. Those that are there can be read all the same.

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
| 28 | 4 | `kind` of what was opened, otherwise 0 |
| 32 | 32 | `handles`, four of 8 bytes |

The kinds, which directories use too:

| Value | Name |
|---|---|
| 1 | `KIND_FILE` |
| 2 | `KIND_DIRECTORY` |
| 3 | `KIND_SYMBOLIC_LINK` |
| 4 | `KIND_OTHER`, a device, a pipe or a socket, which cannot be opened |

An entry of a directory, which `DirectoryEntry` takes apart. The next one starts at a multiple of 8:

| Offset | Size | Field |
|---|---|---|
| 0 | 8 | `next`, the position behind this entry |
| 8 | 4 | `kind` |
| 12 | 4 | length of the name in bytes |
| 16 | | the name |

An `ImageRoot` has 48 bytes (`IMAGE_ROOT_SIZE`):

| Offset | Size | Field |
|---|---|---|
| 0 | 32 | `digest`, the root hash that `veritysetup format` prints |
| 32 | 8 | `blocks`, how many blocks of data the tree covers |
| 40 | 8 | `tree`, where it starts in the partition, in bytes |

The kernel reads the header and each entry once and checks them. A program that changes the ring during
a call can confuse only itself.
