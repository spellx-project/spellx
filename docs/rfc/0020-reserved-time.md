<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0020: Reserved time

## Summary

A thread can reserve time of a CPU: so much in every period. The kernel keeps this promise whatever other
programs do, and refuses a promise that it could not keep.

## Motivation

A sound card plays what is in its buffer, and after 10 ms it needs more. If the program that fills it gets the CPU
2 ms too late, everybody hears it. The same holds for frames on the screen and for input, only that it is
seen or felt.

Shares and priorities do not help here. They say how much a program gets in the long run and who goes first among
threads that are next to each other. A program with high priority still waits if its group has used up its
share.

## Breaking changes

None. A new group has no limits of its own for memory and programs, but it cannot reserve time until somebody
allows it.

## Design

| Number | Name | Arguments | Returns |
|---|---|---|---|
| 34 | `thread_reserve` | `budget`, `period`, both in nanoseconds | 0 |

The calling thread gets `budget` in every `period`. A period lasts from 500 µs to one second, and the budget is
at least 50 µs. Another call replaces the first one, and both count until it has succeeded. Two zeros give the
time back, and so does the end of the thread. A new thread has nothing reserved.

### Who goes first

As long as something is left of the budget, the thread goes before all threads without reserved time.
Among several, the one whose period ends first is next. It is known since 1973 that this way everybody gets their
time by the end of the period, if together they do not want more than the CPU has.

When the budget is used up, the thread is not stopped. It competes with the others until its next period, with high
priority. `yield` gives up the rest of the budget.

After a sleep, the thread goes on with the old period if what is left fits into the rest of it. Otherwise a new
one begins at once. So a thread that wakes up at irregular times, like one for input, goes first as well, but
never gets more than its part.

The time counts for the share of the group as usual. A group gets its time earlier by reserving, and more of it
only if the budget alone is larger than its share.

### What the kernel promises

At most half of each CPU can be reserved, so nobody can stop the others with it. The thread belongs to the CPU
that has promised the time: the one where it runs, or else the one with the least reserved time. It moves there
at once and stays until it gives the time back. If no CPU has enough, the call fails with `ERR_NO_SPACE`.

### Who may

Reserved time is taken from everybody, so it needs a permission. `group_limit` and `group_usage` know a new
resource, `RESOURCE_RESERVED_TIME` = 3, in thousandths of a CPU. The limit of a new group is 0, and the limits of the
groups around it hold as always. Whoever starts a player allows its group, say, 100.

Programs outside of every group belong to the system and only have the limit of the CPUs.

### Inside the kernel

`framework/src/reserve.rs` counts budgets and periods, and the queue in `share.rs` chooses. Both are tested on the
host. The time slice of whoever runs ends when a thread in the queue gets a new budget, or when its own is used
up. Without reserved time, nothing of this costs more than a look at the queue.

Urgent tasks of the kernel, which answer to devices, still go before everything. They are short.

## Alternatives

- **Fixed priorities for sound**, as `SCHED_FIFO` in Linux. A mistake in such a program stops the whole CPU, so nobody
  gets the right, and then a daemon hands it out with a time limit. This is what a budget is.
- **Stopping a thread that has used up its budget** until the next period. It makes it easier to find a budget that is
  too small, but the CPU may have nothing else to do.
- **One promise for all CPUs**, with threads that move. It fits more threads, but the rule for when it works out is
  much worse, and moving costs time.
- **A right on a handle** instead of a limit. It would say whether but not how much.

## Drawbacks

- A program has to know how long its work takes, and that depends on the CPU. A slow one needs a larger budget.
- A thread with reserved time that waits for a lock lends its high priority, but not its budget.
- Two threads with 300 on a CPU do not fit, although together they only sometimes want so much.
- Up to 500 thousandths of a CPU can go to threads that burn them. That is what the limit of the group is for.

## Migration

None.

## Testing

- On the host: periods, sleeping, and three threads with reserved time that always want more next to an urgent one,
  checked after each period.
- In the selftest, all on one CPU: a thread that needs half a millisecond every 10 ms next to four that never sleep, and
  how much one of these gets with two fifths reserved. Groups with limits, and numbers that make no sense.
- Threads end while they have reserved time, and afterwards nothing is reserved any more.

## Open questions

- A frame has a deadline that the screen sets. The period should follow it instead of the clock of the program.
