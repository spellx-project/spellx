<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0010: Shares of the CPUs

## Summary

A CPU divides its time among groups of programs and not among programs. Whoever can end a
group can also give it a larger or a smaller share, and see how much time it has used.

## Motivation

Until now, every program got the same time slice in turn. A service that starts eight programs
got eight times as much as one that does everything by itself, and a program could take almost
the whole CPU by starting copies of itself. RFC 0009 limits how many programs a group has, but
a few that compute all the time are enough to slow down everything else.

## Breaking changes

None. Programs next to each other still take turns.

## Design

### Calls

| Number | Name | Arguments | Returns |
|---|---|---|---|
| 26 | `group_share` | `group`: Group handle with KILL, `share`: 1 to 10000 | 0 |

`group_usage` knows one more resource, `RESOURCE_CPU_TIME` = 2: the nanoseconds that all CPUs
have worked for the group and the groups inside it, since it was made. It never gets smaller,
also when programs end. `group_limit` refuses this number.

A new group has the share 100. A share only means something compared with those next to it. Two
groups with 300 and 100 that both want a CPU get three quarters and one quarter. If one of them
sleeps, the other gets everything, because a share is no limit.

`group_share` needs KILL for the same reason as `group_limit`: the programs that are started in
a group must not be able to raise its share.

### Who is next

Groups inside a group and programs in it stand next to each other. A program counts like a
group with the share 100. So a group with eight programs gets as much as a single program next
to it, and divides that among the eight.

Each of them has a clock on every CPU. It advances while the CPU works for it, and the more
slowly the larger its share is. The scheduler takes the one whose clock is furthest behind,
first among the outermost ones, then inside the group that it has chosen, down to a program.

A program that has slept is not owed the time that has passed. Its clock is moved forward to one
time slice behind the others. This lets it run before those that compute all the time, and
nobody can save up time. A program that comes from another CPU starts even with the others there.

The time in system calls counts for the program that makes them. The work of kernel tasks counts
for nobody.

### Kernel

`framework/src/share.rs` contains the clocks and the queue, without anything that needs a
running machine. Choosing compares the programs in the queue of one CPU with each other. They
are few, and no lock is needed but that of the queue.

## Alternatives

**A ceiling**, such as 20 % of a CPU. It is simple to explain and keeps a phone cool, but the
time that a group may not use is lost for everybody, although a CPU sleeps. It can be added
later as a resource of `group_limit`, because it answers another question.

**Fixed priorities.** A program with a high priority that computes for ever stops all others.
Audio and input need more than a share to be on time, but this belongs to a class of its own
with deadlines.

**A plan with tickets or time budgets for each round.** It gives the same result, but has to be
made again whenever a program sleeps or wakes up.

## Drawbacks

A share counts on each CPU by itself. When a group has many programs on a CPU of its own and
another group has the rest, both get everything they can on their CPUs, whatever their shares
are. Only programs that wait on the same CPU are compared. Moving programs so that the shares
are right for the whole machine needs a view of all CPUs, and this can come later without a
change for programs.

A long time slice of 4 ms is still the shortest unit. A group with a small share waits several
slices for its turn.

## Migration

Existing programs do not change. A program that starts many others may get less than before.

## Testing

- The clocks and the queue have tests on the host: equal turns, shares of 3 to 1, groups inside
  groups, programs that sleep and programs that move.
- In the selftest, two groups keep a CPU busy, one with three times the share and a third of the
  programs. It has to get three times as much.
- The random programs of the selftest run in groups with random shares.

## Open questions

- Shares for the whole machine, see Drawbacks.
