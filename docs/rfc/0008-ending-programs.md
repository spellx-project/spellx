<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0008: Ending programs from outside

## Summary

A program can end another one that it has the right to end, and it can put programs into a
group and end them all at once.

## Motivation

A program ends only when it exits or faults. A shell cannot stop a program that hangs, and a
service manager cannot restart one that no longer answers. Asking over a channel works only
as long as the other side cooperates.

Ending a single process is not enough either. It may have started others, and whoever wants
to stop an application cannot know them. The program could even start new ones faster than
somebody ends them.

## Breaking changes

`spawn` takes a fifth argument. It has to be 0 or a group, and the runtime library has always
passed 0. The right `KILL` widens `RIGHTS_MASK` to `0x1ff`.

## Design

### Calls

| Number | Name | Arguments | Returns |
|---|---|---|---|
| 22 | `kill` | `target`: Process or Group handle with KILL | 0 |
| 23 | `group_create` | none | Group handle |
| 13 | `spawn` | as before, then `group`: Group handle with WRITE, or 0 | as before |

`spawn` returns a handle with KILL. Whoever passes the handle on can remove the right first,
so that the receiver can wait for the process and nothing more.

A process that was ended reports `EXIT_KILLED`, 253. Its handles, memory and pending
operations are released as after any exit. `kill` does not wait for this: when it returns, the
process may still finish the system call that it is in, but it never runs its own code for
longer than it takes to interrupt its CPU. `process_wait` waits for the end. Ending a process
that has ended already is not an error, because its end can always come first.

### Groups

Every process belongs to the group of the process that started it, or to the one that `spawn`
names. A process cannot leave its group. A group that a program creates lies inside the group
of that program. A program can thus start others only within the reach of those who can end
its own group, unless somebody hands it another group. Groups can be nested eight deep.

Ending a group ends every process in it and in the groups inside, the caller included if it is
one of them. The group stays ended. `spawn` and `group_create` fail in it with
`ERR_CANCELED`, so a process that starts others in a loop cannot escape.

Closing a handle to a group ends nothing.

### Kernel

`kill` only marks the process and makes sure that a CPU looks at it: it wakes the process if
it waits, and interrupts the CPU if it runs. The process then ends where it would have
entered its program again. All its resources are thus released by one CPU, at a point where
the kernel does nothing on its behalf.

A new process joins its group under the same lock that marks the group as ended. It is either
seen by the one who ends the group or refused.

## Alternatives

**A signal that the program can handle.** Asking a program to save its work and leave is
useful, and a message on a channel does it without new kernel mechanisms. What the kernel has
to add is the part that works when the program does not answer.

**Ending the children together with the parent.** This saves the group, but a launcher that
exits would take its applications along, and a crashed service would take everything that
depends on it.

**Ending a group when its last handle is closed.** A supervisor that crashes would then not
leave anything behind. It would also make every lost handle fatal. It can be added as an
option of `group_create`.

**Going through the list of all processes.** There is no such list for programs, because it
would tell everyone what runs on the machine.

## Drawbacks

Data that a program has not yet written is lost. This is the same as after a fault or a power
cut, and programs have to survive both.

## Migration

Existing programs do not change.

## Testing

- Programs that compute, wait for a message, sleep, wait in a ring or have not started yet are
  ended from another CPU, without a pause in between so that the call meets every state.
- A handle without KILL ends nothing.
- A group with programs that keep starting others, also in groups of their own, is ended.
  Afterwards the kernel has as many processes and as much memory as before.

## Open questions

- Limits for groups, such as memory and CPU time, build on this and come later.
