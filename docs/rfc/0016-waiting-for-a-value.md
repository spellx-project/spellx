<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0016: Waiting for a value in memory

## Summary

A thread can sleep until somebody changes a number in memory. Locks built on this call the kernel only if a
thread really has to wait.

## Motivation

Threads of a program share data and need locks. With events alone, taking a free lock is a system call. Most
locks are free most of the time, and then an atomic instruction is enough.

## Breaking changes

None. There are two new system calls and one new error.

## Design

| Number | Name | Arguments | Returns |
|---|---|---|---|
| 31 | `address_wait` | `address`, `expected`, `deadline`, `slack` | 0 |
| 32 | `address_wake` | `address`, `count` | how many it has woken |

`address` belongs to a number of 32 bits. `address_wait` compares it with `expected` and puts the thread to
sleep if they are equal. Otherwise it returns at once. The comparison and falling asleep are one step for
everybody who calls `address_wake`: whoever changes the number first and then calls it never misses a thread.

`address_wake` wakes the threads that have waited longest, up to `count` of them. The result 0 of
`address_wait` only means that it is worth looking at the number again. The deadline and its slack are those of
`sleep_until`, and a wait that ends this way fails with `ERR_TIMED_OUT`.

### Which memory

Two addresses mean the same if the same byte lies there. For memory that was mapped from an object, the kernel
remembers the object and the offset, so programs that share memory can wait for each other, wherever each of
them has mapped it. For the memory that a program started with, it remembers the program and the address.

Neither call needs a handle. Reading the number has to be allowed, and nothing more: who can read shared
memory can wake others that wait there. A thread must expect that anyway.

### Inside the kernel

The waiting threads stand in 64 lists, and a hash of the place selects one. The lock of the list is held while
the kernel compares the number and while somebody takes threads out. Whoever takes a thread out has to wake it.
A deadline and the end of a program do the same, so a wakeup never goes to a thread that has already left.

A thread stands in one list at most, and its place was paid for when it was created. So waiting never fails
because of memory.

## Alternatives

- **An operation of a ring.** Good for programs that wait for many things, but too long a way for a lock. It
  can be added on top.
- **64 bits or 8 bits.** Every lock that we know of gets along with 32. Another size would be another call.
- **A mutex in the kernel**, with an owner. It would help with priorities, see below, but the kernel would have
  to understand the lock.
- **The names of Linux.** `futex` has grown to thirteen operations. Two are enough here.

## Drawbacks

- A thread that holds a lock and does not get the CPU keeps others waiting, however urgent they are. The
  scheduler has no priorities yet. When it gets them, the kernel has to learn who owns a lock.
- If the memory is unmapped while a thread waits, nobody can wake it there any more, except through another
  mapping of the same memory.

## Migration

None.

## Testing

Threads change two numbers under a lock of the runtime and give up the CPU in the middle. Others test deadlines,
the order of waking, wrong addresses and the end of a program. Two programs take turns with a number that has a
different address in each of them.

## Open questions

- Waiting for a number in a ring.
- Owners of locks, once there are priorities.
