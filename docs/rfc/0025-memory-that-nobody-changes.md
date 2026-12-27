<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0025: Memory that nobody changes any more

## Summary

A program can seal a memory object. From then on nobody can change its contents, not even the program itself.
Whoever gets a handle can ask for this and for the size, and then read the memory in place.

## Motivation

A message has at most 256 bytes. For a picture, a file or a long list, programs send a handle for a memory object, which
costs the same for one page as for 16 MiB. But the receiver faces two problems.

It does not know how large the object is, and reading past the end is a fault. The sender can write the size into
the message, but the receiver must not believe it.

And the sender can still change the memory. It could show one picture to the check and another one to the code
behind it. So a careful receiver has to copy everything before it looks at it, and this is what the handle was
meant to avoid.

## Breaking changes

None. There is a new error, `ERR_IN_USE`.

## Design

| Number | Name | Arguments | Needs | Returns |
|---|---|---|---|---|
| 44 | `memory_seal` | `memory` | WRITE | 0 |
| 45 | `memory_info` | `memory` | READ | the size in bytes, 1 if it is sealed and otherwise 0 |

`memory_seal` succeeds only if nobody can write to the memory at this moment. Otherwise it fails with `ERR_IN_USE`:

- a program has mapped it with WRITE, the caller included,
- a disk or a file works with it.

So the sender fills the memory, unmaps it, seals it and sends the handle.

Sealing cannot be undone. Handles keep the right WRITE, but it is good for nothing any more: a mapping is read-only, and
reading from a disk or a file into the memory fails with `ERR_ACCESS_DENIED`. Sealing twice does no harm.

The kernel itself writes into memory that is used as a ring. Such memory can never be sealed, and sealed memory is
never a ring. Both fail with `ERR_INVALID_ARGUMENT`.

Files that were loaded and files of the initramfs are sealed from the start, because nobody ever had WRITE.

### Kernel

Each object counts the mappings with WRITE. A mapping counts until no CPU can use it any more, so also while other CPUs
still have to forget it. Whether a disk works on the object, the kernel sees from the number of those who keep its
pages. Counting, sealing and everything that starts to write use the same lock, so nobody slips through in between.

### Runtime

`memory_with` makes sealed memory in one step. `Sealed::open` asks for size and seal, maps the memory, and gives it out as
a plain slice of bytes. This is sound, because the contents cannot change behind the back of the compiler.

## Alternatives

- **Handing over the only handle.** The kernel would have to know that there is no other one, and no mapping. A
  sender could then not keep the data for the next receiver.
- **Taking away the mapping of the sender during `memory_seal`.** Its next access would be a fault in the middle of
  something else. A program that forgets to unmap should learn of it at the right place.
- **Copy on write.** The receiver gets a copy that costs something only if the sender writes. This needs a fault handler
  in the kernel for the memory of programs. Sealing covers the common case without it.
- **Seals for single kinds of access**, like those of Linux for `memfd`. Size never changes here, and nobody has
  needed the others.

## Drawbacks

- The memory counts for the group that has created it, as long as anybody has a handle. A receiver that keeps it costs
  the sender something.
- Reading 16 MiB without a copy still means mapping 4096 pages. For a few hundred bytes, two messages are
  cheaper.

## Migration

None.

## Testing

In the selftest, a program tries to seal memory that it or another one has mapped, that a file is read into, and that is a
ring. It writes to sealed memory in every way that there is. Threads map, write, unmap and seal at the same time, and what
was sealed must not change. The random programs and the test without memory use both calls.

## Open questions

- A type for large data in the interface language, so that generated code does all this by itself.
- Letting the receiver pay for what it keeps.
