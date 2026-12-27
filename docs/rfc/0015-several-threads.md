<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0015: Several threads in a program

## Summary

A program can start more threads, up to 256. They share its memory and its handles, and the scheduler
runs each of them on its own.

## Motivation

Until now, a program could use only one CPU, and it stopped as a whole when it waited for something. The
renderer of an interface, a file system in a program and every port of an existing program need more.

## Breaking changes

None for programs. There are two new system calls. `process_wait` and the ring operation for the end of a
process take a handle for a thread too.

## Design

### System calls

| Number | Name | Arguments | Returns |
|---|---|---|---|
| 29 | `thread_create` | `entry`, `stack`, `argument`, `thread_pointer` | a handle |
| 30 | `thread_exit` | `code` | never |

A thread begins at `entry` with `argument` in the first register. Its stack is memory that the program has
mapped before, and `stack` is the end of it. The kernel does not make stacks, because only the program knows
how large they have to be. `thread_pointer` goes into the register that both architectures have for data of
a thread, `TPIDR_EL0` or `tp`.

The handle has the rights WAIT, DUPLICATE and TRANSFER. It is good for exactly one thing: to find out when
the thread has ended, and its exit code. Only then may the program use the stack for something else.

### The end

- `exit` ends the whole program, whichever thread calls it.
- A fault in one thread ends the whole program. The others could not go on with memory in an unknown state.
- `thread_exit` ends one thread. If it was the last one, the program ends with this code.
- A thread cannot end another one. It would leave locks behind that nobody ever opens.

`kill` for the program ends all threads. Each of them stops before it would enter the program again, and the
memory of the program is free only after the last CPU has left it.

### Inside the kernel

What was the state of a process is now that of a thread: its registers, what it waits for, its CPU, and
the time that it has used. The run queues hold threads. The process keeps memory, handles, the operations of
its rings and its exit code.

Objects still remember which processes wait, not which threads. Whoever wakes a process looks for its
threads that wait for this object and takes the one that has waited longest.

Every thread counts as much as a program within its group. A program with many threads so gets more time
than one with a single thread, unless somebody has put it into a group of its own. See RFC 0010.

### What programs could not do before

System calls of one program now run at the same time. The kernel relied on the opposite in a few places: a
handle that a call had looked up could not disappear before the call ended. Now a call holds the object if it
is going to use it for longer, and `spawn` fails with `ERR_BAD_HANDLE` if another thread has closed or given
away one of the handles in the meantime.

## Alternatives

- **Threads as programs that share memory.** Linux does this. Handles would need a shared table anyway, and
  every question about the end of a program would have two answers.
- **Threads only in the program**, switched without the kernel. They cannot use a second CPU. A program can
  still do this on top.
- **A right to end a thread.** See above. Windows has it and warns against it.
- **The kernel makes the stack.** It would need a size, a rule for guard pages and a moment to free it. The
  library does all that in ten lines.

## Drawbacks

- To wake one of many threads, the kernel looks at all of them. The limit of 256 keeps that short.
- Locks between threads need an event for now, so every wait for one is a system call. Waiting for a value in
  memory comes later.

## Migration

None.

## Testing

A program in the selftest has threads that count together, share a channel, an event and a ring, close handles
that others wait with, and reach the limit. Others end while their threads run, sleep and wait, by themselves,
through a fault or from outside. Eight threads call the kernel at random and close the handles of each other.

## Open questions

- Waiting for a value in memory.
- Names of threads, for the report about a crash.
- A thread that stays on one CPU.
