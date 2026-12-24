<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0007: Clocks and timers for programs

## Summary

Programs can read a monotonic clock, sleep until a point in time, and wait for messages,
events, exits and deadlines in one place: the ring that they already have. A waiting ring
operation can be cancelled.

## Motivation

A program cannot tell the time today, and it cannot wait for anything with a limit. A
compositor needs both for every frame, a network stack for every connection, and any
program that talks to another needs a way out when no answer comes.

It also cannot wait for two different things. `channel_read`, `event_wait` and
`process_wait` each block for one object, so a program that serves a channel and watches a
child has to poll. The ring comes close: it holds many operations and waits for the first
that ends. It only lacks the other kinds of waiting.

## Breaking changes

None. The change adds two system calls, four ring operations and one error. Old ring
operations and the layout of the ring stay as they are.

## Design

### Clock

Time is a number of nanoseconds as a `u64`, counted from about the start of the machine and
the same for all programs. It never goes back and does not stop while the CPUs sleep. It says nothing about the date, which needs a
clock chip or the network and belongs to a service.

| Number | Name | Arguments | Returns |
|---|---|---|---|
| 18 | `clock_read` | none | the time in nanoseconds |
| 19 | `sleep_until` | `deadline`, `slack` | 0 when the time has come |

A deadline is a point in time and not a duration. A program that does something every 16
milliseconds adds 16 milliseconds to the last deadline, and no delay adds up. A deadline
in the past ends the wait at once.

No wait ends before its deadline. `slack` says how much later it may end, in nanoseconds.
The kernel uses this to serve several deadlines with one interrupt, which lets a CPU sleep
longer. Zero asks for the earliest moment that is possible.

### Ring operations

| Opcode | Name | Fields | Completes |
|---|---|---|---|
| 3 | `RING_OP_WAIT_UNTIL` | `buffer`: deadline, `length`: slack | at the deadline |
| 4 | `RING_OP_EVENT_WAIT` | `channel`: event handle with WAIT | when it has taken a signal |
| 5 | `RING_OP_PROCESS_WAIT` | `channel`: process handle with WAIT | after the exit, with the exit code in `length` |
| 6 | `RING_OP_CANCEL` | `buffer`: `id` of the operation to cancel | at once |

A cancelled operation completes with `ERR_CANCELED`, and the cancelling one with 0. A result
that arrives at the same moment wins, so a program looks at the completion of the cancelled
operation itself and never has to guess whether a message was taken. If no operation of the
ring with this `id` waits any more, the cancelling one completes with `ERR_NOT_FOUND`.

A read with a time limit is a read and a `RING_OP_WAIT_UNTIL` in the same ring. Whichever
ends second is cancelled.

### Kernel

Every CPU keeps the deadlines that programs on it have asked for, sorted by the latest
moment at which each may be served. An urgent task sleeps until the first of these and then
serves every deadline at the front that has been reached. Setting an earlier deadline wakes
the task.

The work per deadline does not grow with the number of processes, and an idle CPU without
deadlines takes no timer interrupts.

## Alternatives

**Timer objects with handles.** A timer would be created, set, waited for and closed, four
calls in place of one, and take a place in the handle table. The one thing that they add is
that a program can give a timer to another one, and nothing needs that.

**A timeout argument for every blocking call.** This serves the simple cases, but leaves
the program unable to wait for two objects. With the ring operations both come together.

**Reading the clock without a system call.** The CPU can let programs read its counter,
which takes a few nanoseconds in place of a system call. Programs then get a precise clock
that the kernel cannot take away or make coarser, and attacks that read secrets out of the
cache need exactly that. The kernel keeps the counter closed for now. It can be opened later
for single programs, such as the compositor, without a change to anything described here.

**Seconds and nanoseconds as separate fields.** 64 bits of nanoseconds last for 584 years.

## Drawbacks

A program that waits for one object with a time limit needs a ring, which takes more code
than an argument would. The runtime library hides this.

## Migration

Existing programs do not change.

## Testing

- Programs check that no wait ends early, that a deadline in the past ends at once, that a
  timer and a waiting read share a ring, and that both can be cancelled.
- Programs on every CPU sleep and wait at the same time.
- The test with random arguments covers the new calls and operations.

## Open questions

- Which programs may read the counter of the CPU directly, and how they get that right.
