<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0026: Waits that end

## Summary

Every call that waits takes a deadline. Another thread can also end a wait, or the next one if there is none right
now.

## Motivation

A program that asks another one for something can wait for ever if that one has a mistake. Today only a
[ring](../rings.md) can put a limit on a wait, with a second operation that has to be cancelled afterwards. This is a
lot for the most common case.

There is also no way to look without waiting, such as whether a message is there. And a program that wants to end
cannot tell its threads, because they sleep in calls that nobody can interrupt. All it can do is `exit`.

## Breaking changes

These calls have new arguments. Whoever calls the kernel directly has to pass `NO_DEADLINE` for the old behaviour. A 0
means that the call does not wait. The runtime does this, and its functions stay as they were.

The handle of a new thread has the right SIGNAL in addition.

## Design

| Number | Name | New arguments, after the old ones |
|---|---|---|
| 3 | `channel_read` | `deadline` |
| 9 | `ring_enter` | `deadline`, `slack` |
| 11 | `event_wait` | `deadline`, `slack` |
| 14 | `process_wait` | `deadline`, `slack` |
| 43 | `channel_call` | `deadline`, `slack` |

They mean the same as for `sleep_until` and `address_wait`. When the deadline comes first, the call fails with
`ERR_TIMED_OUT`, and nothing is lost: a message, a signal or a result that arrives later is there for the next call. If it
is already in the past, the call takes what is there and never sleeps.

`channel_read` has no room for a slack, so it is 0. A program that waits often and is not in a hurry uses a ring.

A `channel_call` that ends this way has sent its message, and the second result says so. The answer can still
come. Before the next question, the caller has to read it, or open a new channel.

### Cancelling

| Number | Name | Arguments | Needs | Returns |
|---|---|---|---|---|
| 46 | `thread_cancel` | `thread` | SIGNAL | 0 |

If the thread sleeps in one of these calls or in `sleep_until`, the call fails with `ERR_CANCELED`. Otherwise the next
one does that would sleep. One that finds something at once still returns it, so nothing is lost here either. Several
cancellations before the thread notices are the same as one.

So there is no moment at which a cancellation comes too early. What it means is for the program to decide. Usually
the thread looks at a variable and ends.

`address_wait` is not affected. It is the inside of locks, and a lock has no way to pass an error on. Whoever waits
there for something else gets woken with `address_wake`.

## Alternatives

- **A call of its own that sets a limit for the next wait.** Two calls in place of one, and a limit that nobody has
  used up would hit the wrong wait.
- **0 for no deadline**, so that nothing breaks. Then there would be no number for not waiting at all, and
  `address_wait` would be the other way round.
- **Ending a thread from outside.** It could have a lock or be in the middle of a change. Everybody who has
  tried this has regretted it.
- **A cancellation only for a thread that waits right now.** The caller cannot know whether it does.

## Drawbacks

- After `ERR_TIMED_OUT` from `channel_call`, the caller has to deal with a late answer.
- Each wait with a deadline costs an entry in the list of deadlines, about as much as one `sleep_until`.

## Migration

The runtime passes `NO_DEADLINE`. The new functions end with `_until`.

## Testing

In the selftest, a program lets every call run into its deadline, asks without waiting, and cancels before, during and
after each wait. Two threads send messages while a third one reads with deadlines that nearly always come at the same
moment, and no message may be lost or come twice. The test without memory covers the new list entries.

## Open questions

None.
