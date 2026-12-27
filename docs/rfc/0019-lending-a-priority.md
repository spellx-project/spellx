<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0019: Lending a priority to the owner of a lock

## Summary

A thread that waits for a lock tells the kernel who has it. Until the lock is free, that thread is at least as
urgent as the one that waits.

## Motivation

RFC 0018 gives threads priorities. The thread that draws the screen has a high one, and one that loads pictures
a low one. Both use the same list, behind a lock. If the second one is interrupted while it has the lock,
every thread with normal priority runs before it, and the screen waits for all of them. The higher the
priority of a thread, the more it hurts when it has to wait for a slow one.

## Breaking changes

None for programs that use the runtime. `address_wait` has a fifth argument, which was ignored before.

## Design

| Number | Name | Arguments | Returns |
|---|---|---|---|
| 31 | `address_wait` | `address`, `expected`, `deadline`, `slack`, `owner` | 0 |

### Numbers of threads

Every thread has a number that no other one has, also in other programs. It is never 0, and its highest bit is
never set, so there is room for a mark next to it in 32 bits. A thread finds its number in the second
register when it starts, the first thread of a program too. The runtime keeps it where the thread pointer
points to.

A lock holds the number of its owner, or 0 if it is free. Taking a free lock is still one atomic instruction
without the kernel, and the kernel does not have to know the lock.

### Lending

`owner` is the number of a thread in the same program, or 0. While the caller sleeps, the owner has the
priority of the caller if that one is higher. If the owner waits for somebody itself, this goes on from one to
the next. A number that no thread of the program has means nobody.

It is the turn of the owner too, because the caller would have been next. The owner may have used more time
than others in the group before. That stays in the books: when it does not get a priority any more, its
clock is set forward again by as much as it was set back.

When `address_wake` wakes one thread, the others that wait at the same address and have named an owner now wait
for this one, because it takes the lock next. If another thread was faster, the woken one waits again and
names it, and so all of them lend to the right thread again. When several are woken at once, the rest lends to
nobody until they wait again.

### Inside the kernel

A thread has the priority that it has chosen and the one that counts. `settle` in `kernel/src/userland/lending.rs`
works out the second for all threads of the program, whenever one begins or ends to wait for an owner or
chooses a priority. That is one pass over at most 256 threads with a single lock, and there is no state
that could become wrong over time. A program that has never chosen a priority skips all of it.

Threads that wait for each other in a circle all get the highest priority among them. They will not
go on anyway, and it only concerns their own group.

## Alternatives

- **A mutex in the kernel** knows its owner by itself. But then every lock is an object, or the kernel has to
  read and write the lock as `futex` does with `FUTEX_LOCK_PI`. The rules for that fill a manual.
- **A handle for the owner.** The kernel would not have to trust a number. But the number can only
  name a thread of the same program, and a wrong one only harms this program.
- **Raising everybody who takes a lock** to a fixed priority. It needs a system call or a write for each lock,
  also when nobody waits.
- **Changing only what has to change**, thread by thread, instead of working out everything again. It is faster
  with many threads and hard to get right when several CPUs do it at the same time.

## Drawbacks

- A lock between two programs lends nothing. The number means nobody in the other program.
- Only locks lend. A program that waits for the answer of a service does not make the service more urgent. That
  belongs to requests and answers over channels.
- An owner on a busy CPU does not move to one that is idle.

## Migration

`Mutex` in the runtime does all this. A lock that was built on `address_wait` itself keeps working without lending.

## Testing

- On the host: chains, circles, owners that do not exist, and that the time is paid back.
- In the selftest, an urgent thread waits for a lock whose owner waits for a second lock, which a third thread
  has. Both have low priority, and others compete for the same CPU. The urgent one has to get its lock in
  about the time that the work of the third one takes. Without lending, this test fails.
- Threads with random priorities and owners are ended while they wait.

## Open questions

- Lending to a service that answers a request.
