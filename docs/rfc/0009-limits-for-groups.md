<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0009: Limits for groups

## Summary

Whoever can end a group of programs can also limit how much memory its programs use and how
many of them run.

## Motivation

One program can take all memory of the machine except for the reserve of the kernel. Nothing
else can then start or grow, and nobody can see who is to blame. A program that starts others
in a loop does the same with the CPUs. With groups from RFC 0008 both can be ended, but only
after somebody has noticed, and by then the rest of the system has suffered.

## Breaking changes

None. `group_create` returns a handle that has READ too.

## Design

### Calls

| Number | Name | Arguments | Returns |
|---|---|---|---|
| 24 | `group_limit` | `group`: Group handle with KILL, `resource`, `limit` | 0 |
| 25 | `group_usage` | `group`: Group handle with READ, `resource` | how much is in use |

| Number | Resource | Counts |
|---|---|---|
| 0 | `RESOURCE_MEMORY` | bytes |
| 1 | `RESOURCE_PROGRAMS` | programs that have not ended |

A new group has no limits, and the largest number removes one. A limit holds for the group and
all groups inside it together. A group inside another can have limits of its own, but they
only add to those around it.

A call that would go over a limit fails and changes nothing: with `ERR_NO_MEMORY` for memory,
the same as when the machine has none, and `spawn` with `ERR_NO_SPACE` for programs. A limit
below what is in use ends nothing and takes nothing away. It only stops the group from growing.

`group_limit` needs KILL and not WRITE. A program may get a group to start others in, and
must not be able to raise its limits. On the other hand, a limit of zero can hurt a group as
much as its end.

### What counts

A group pays for what its programs make the kernel allocate:

- memory objects, from `memory_create` until the last handle and the last mapping are gone,
- the code, data and stack of each program, and its page tables,
- the kernel's own memory for processes, groups, channels, events, open files, partitions and
  mappings,
- messages, until somebody reads them.

The group of the program that made the call pays, also after it has passed the object on. The
receiver could otherwise be filled up by its clients, and a sender could get rid of its costs.
So a service that keeps memory of its clients uses up their limits and not its own.

Sizes of kernel objects are close and not exact. The heap rounds them up, and tables that have
grown never shrink. Programs outside of any group, which are those that the kernel starts,
are not counted.

### Kernel

Every object holds a `Charge`, which gives back what it has taken when it is dropped. An
object can thus not be freed without its costs, and an error in the middle of a call undoes
them by itself. The numbers are atomic counters in a chain of budgets, one for each group. No
lock is taken, and programs without a group pay nothing for the mechanism.

## Alternatives

**Counting only memory objects.** Channels and messages would then be a way around the limit,
because a program can put channels into each other and hold any number of them.

**Dividing the memory of a shared object among all who map it.** It is fairer for libraries,
but what a group uses would then change without anything that it does, and a program could
fail because another one has ended.

**Moving the costs to the receiver with the handle.** Every call that hands over an object
could then fail for a reason that lies with the other side.

**Ending programs that go over the limit.** This is the only way when memory is handed out on
first use. Here all memory is allocated in the call that asks for it, so the call can fail and
the program can react.

## Drawbacks

A program that has given an object to somebody who never frees it cannot get its costs back.
It has to trust those that it gives memory to, or start in a group of its own.

Several calls at the limit can all be refused, although one of them would have had room,
because each takes the costs for a moment before it finds out.

## Migration

Existing programs do not change. They have no limits.

## Testing

- The budgets have tests of their own, with threads that take and give back at the same time.
- A program takes all it can as memory and as channels inside each other, gives it back and
  does it again.
- A limited program makes a group without limits inside its own and still cannot start more.
- Programs that start others in a loop stay within their limits. After their end, the group
  uses nothing.

## Open questions

- Time on the CPUs is not limited. It needs a decision on whether a group gets a share or a
  ceiling.
- The bandwidth of disks is not limited.
