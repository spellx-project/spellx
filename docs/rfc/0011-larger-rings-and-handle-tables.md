<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0011: Larger rings and handle tables

## Summary

A program chooses how many operations its rings have room for, from 8 to 256. It can have 4096
handles and 1024 operations that wait. The kernel takes memory for them only when a program needs
it, and counts it as memory of the group.

## Motivation

Eight operations, 64 handles and 64 waiting operations were enough for tests. A compositor has a
channel, a few memory objects and events for every window, and a network service waits for every
connection. Both would run into these limits with a few dozen clients. A disk also works faster
when it knows more than eight requests at a time.

Raising the constants alone would be wrong. Every program would pay for tables that few of them
use, and a program could make the kernel hold much memory that no limit counts.

## Breaking changes

- `RING_VERSION` is 2. The header has a new field `entries` at offset 24, and the place of the results
  depends on it.
- `RING_SIZE`, `RING_SUBMIT_CAPACITY`, `RING_COMPLETE_CAPACITY`, `RING_COMPLETE_OFFSET` and
  `RING_HEADER_SIZE` are gone. `ring_size(entries)` replaces the first one.
- `Ring::new` and `Ring::init` of the runtime are replaced by `Ring::create(entries)`.
- A handle may also be refused with `ERR_NO_MEMORY`, when the limit of the group leaves no room for a
  larger table.

## Design

### Rings

`entries` is a power of two and says how many operations and how many results a ring has room for.
One number for both is enough, because the kernel keeps results that find no room.

The kernel reads the header again in every call and checks that the ring fits into its memory. It
does not remember the size. A program that changes the number confuses only itself, like one that
changes the counters.

The kernel used to copy the whole ring for each access. With 256 entries, this would be 28 KiB for
every operation. It now reads the header and the one entry that it needs, each once. The same code
runs on both sides and puts a fence between an entry and the counter that covers it. The program's
side had none, so on several CPUs it could have read an entry before it was written.

A call takes as many operations as the ring has room for. 256 is the most because the kernel is busy
for one program during this time.

### Operations that wait

They are in a tree, ordered by age, so that the result of a disk finds its operation without a
search. The kernel looks through all of them when an object changes that one of them waits for. This
is the reason for the limit of 1024.

### Handles

The table consists of parts with 64 places. A larger table is a longer list of parts, and nothing in
it moves. Free places form a list inside the table. Finding a handle takes the same time as before.

### Memory

A program pays for each 64 handles and each 64 waiting operations when it first needs them. The memory
goes back when the program ends. A table does not become smaller before, because a program that
needed many handles once will probably need them again.

## Alternatives

- **Two system calls for making and changing a ring.** The kernel would know the size and could keep
  the memory mapped. A ring in ordinary memory needs neither, and it can be shared like any other
  memory.
- **More results than operations**, as in io_uring of Linux. There, results can be lost or stop the
  ring when nobody reads them. Here they wait in the kernel.
- **One vector for the handles.** It has to be copied when it grows, and 4096 handles need 160 KiB in one
  piece, which may not exist after a while.

## Drawbacks

- A program that waits for 1000 things makes the kernel look at 1000 operations for each event. A list
  for each object of the operations that wait for it would be faster.
- Memory of a table that was large once stays with the program.

## Migration

Programs create rings with `Ring::create(8)` and get what they had before.

## Testing

- Tests on the host fill rings of several sizes, tables up to their limit, and reuse places.
- In the selftest, a program has 4096 handles and 1024 operations that wait, is refused one more of
  each, cancels 256 operations and waits for 256 at once. Another one runs into the limit of its
  group. The random rings have different sizes and sizes that do not fit.

## Open questions

None.
