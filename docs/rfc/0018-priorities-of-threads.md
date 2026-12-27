<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0018: Priorities of threads

## Summary

A thread can be more or less urgent than the others in its group. An urgent one gets more of the CPU and
gets it sooner. What a group gets compared with other groups does not change.

## Motivation

All threads of a group are the same to the scheduler so far. A program that draws the screen with one thread and
decodes pictures with four others gives a fifth of its time to the screen. And whoever wakes up has to wait
until the running thread has used up its time slice, which can take 4 ms. For an answer to a touch or a key,
this adds up.

## Breaking changes

None. There is one new system call, and without it everything stays as it is.

## Design

| Number | Name | Arguments | Returns |
|---|---|---|---|
| 33 | `thread_priority` | `priority`: 0 for low, 1 for normal, 2 for high | what it was before |

The call is about the calling thread. A program starts with normal, and a new thread with the priority of the
thread that starts it. Any other number fails with `ERR_INVALID_ARGUMENT`.

### More time

RFC 0010 gives each thread a clock that advances while it runs, and the one furthest behind is next. With high
priority the clock runs eight times slower than with normal, and with low priority eight times faster. So a
thread with normal priority gets eight times as much as one with low priority next to it, and that one still
moves on.

This is a priority without a dead end: a thread that computes for ever slows the others down, but does not stop
them. A lock that a slow thread holds is free again some time later.

### Sooner

When a thread wakes up on a CPU that runs a less urgent one, the kernel compares their clocks like those of two
threads that wait. If the running one has not had less time, it gives up the CPU at once.

The two can belong to different groups. Then the clocks of the groups decide, so a group that has already had
more than its share cannot push in.

### No right is needed

A priority only divides what the group gets. The clock of the group itself runs as before. That is why a
program can choose it freely, and why there is no limit to set.

In a group with several programs, all of them compete with each other, just as they already do by starting more
threads. Programs that must not take time from each other belong into different groups. That holds for memory
too, see RFC 0009.

Programs outside of every group compete with the groups next to them. Only what the system itself starts belongs
there.

### Inside the kernel

The factor is a part of the clock in `framework/src/share.rs`, and so is the decision who takes over. The
kernel marks the CPU and interrupts it if it is another one. The mark is only a hint: the queue decides who is
next. If it comes too late, the next choice sees the thread anyway.

A thread with low priority does not move to a faster CPU.

## Alternatives

- **The more urgent one always goes first.** This is simple and common in small systems. But then a thread that
  never sleeps stops all others in its group, and one that waits for a lock of such a thread waits for ever.
- **Priorities across all groups.** They need a right and a rule who may have it, and in the end every program
  asks for the highest. Shares already say which group matters more.
- **Forty steps** like the nice values of Unix. Nobody can tell what the difference between 7 and 8 means for
  a program. Three have a meaning: somebody waits for it, the usual, nobody waits for it. The numbers leave
  room at the top.
- **A priority for another thread, through its handle.** Nobody has needed it. It can be added with a right of
  its own.

## Drawbacks

- An urgent thread can wait for a lock that a thread with low priority holds, while others with normal
  priority get most of the time. It goes on in the end, but late. For this the kernel has to learn who owns a
  lock.
- High is no promise. Sound needs the CPU by a certain time, and that takes a class with deadlines.
- A program that wakes an urgent thread very often causes as many changes between threads.
- Kernel tasks with normal priority still get their time slice before an urgent program.

## Migration

None.

## Testing

- On the host: how much each priority gets, two groups of which one has only urgent threads, and when a thread
  takes over.
- In the selftest, a normal and a low thread compute on one CPU, and their results are compared. Then a thread
  wakes an urgent one 51 times without going to sleep itself, and the usual delay has to be shorter than half
  a time slice.
- The random programs change their priority too.

## Open questions

- Owners of locks, so that an urgent thread lends its priority to the one it waits for.
