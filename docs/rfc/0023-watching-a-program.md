<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0023: Watching a program

## Summary

A program can watch another one. If a thread of it does something that the CPU refuses, the thread stops and
does not end the program. The watcher looks at the registers and the memory, changes them if it wants to, and
decides how it goes on.

## Motivation

A crash prints one line with two addresses. Finding the reason needs more: the registers, the stack, the calls that
led there. Only the kernel has them, and it throws them away with the program.

What to do with them does not belong into the kernel. One program writes a report, another one is a debugger, a
third one emulates an instruction that this CPU does not know. All of them need the same three things: to
learn of the fault, to read and write the state, and to let the thread go on.

## Breaking changes

None. The handle that `spawn` returns has READ and WRITE in addition. A program that passes it on should leave
them out, unless the receiver may watch.

## Design

| Number | Name | Arguments | Needs | Returns |
|---|---|---|---|---|
| 38 | `process_watch` | `process`, `event` | READ and WRITE, SIGNAL | a handle for the new object |
| 39 | `fault_read` | `watch`, `fault` | READ | the number of the thread |
| 40 | `fault_answer` | `watch`, `thread`, `action`, `registers` | WRITE | 0 |
| 41 | `watch_read` | `watch`, `address`, `buffer`, `length` | READ | the number of bytes |
| 42 | `watch_write` | `watch`, `address`, `buffer`, `length` | WRITE | the number of bytes |

`process_watch` makes an object of the new type `Watch`. A process has at most one. From then on, a fault stops the
thread and signals the event. The other threads go on. An event can be waited for alone or in a ring, so one
watcher can look after many programs.

`fault_read` tells of each fault once, the oldest first: which thread it was, what it did, the address, and
all registers. If there is nothing new, it fails with `ERR_NOT_FOUND`.

`fault_answer` lets the thread go on, or ends the program as if nobody had watched. When it goes on, it gets
the registers of the watcher, or keeps its own if the pointer is 0. It then repeats the instruction, unless the
watcher has moved the program counter.

`watch_read` and `watch_write` copy up to 64 KiB of the memory of the program, at any time. The other program
needs the same right to its memory as for a copy of its own, so nobody can write to code.

### The end

The watch is over when the last handle for it is closed, which also happens when the watcher ends. If threads are
stopped at this moment, their program ends with the exit code of a crash. So nobody waits for a watcher that is
gone. If the handle for the process was lent, the end of the loan is the end of the watch.

The program can be ended with `kill` while threads are stopped. After its end, all calls except closing the handle
fail with `ERR_CANCELED`.

### Registers

The description has the same layout on both architectures: 32 general registers, the program counter, flags, the
thread pointer, and 32 registers of 128 bits for floating-point numbers with their two control registers. What an
architecture does not have is 0, and the kernel ignores it.

The program counter and the stack pointer can have any value, because the worst that can follow is the next fault. Of
the flags, only those that the program could set itself are taken over.

### What is no fault

Errors that the hardware reports about itself, such as broken memory, end the program at once. They can come long
after the instruction that caused them, and nothing in the registers helps against them.

## Alternatives

- **Signals, as in Unix.** The handler runs in the program that has just gone wrong, with its broken stack. It is
  also the wrong place for a debugger, which needs a second interface then.
- **The report as a message in a channel.** The registers need 800 bytes and a message has 256. A queue that is
  full would also need an answer.
- **A core file written by the kernel.** The kernel would need a format, a place and a limit for it. A watcher can
  write one.
- **KILL is enough to watch.** Whoever may end a program could then read its keys.
- **Several watchers for one program.** Who answers first? A watcher can pass on what it learns.

## Drawbacks

- Two programs that watch each other can both stop, and so does one that watches itself with its only thread.
  Somebody else has to end them, as for any other program that hangs.
- A program that has taken a lock in shared memory keeps it while it is stopped.

## Migration

None.

## Testing

- On the host: the layout of the description.
- In the selftest, a program watches others that read, write and jump to addresses that do not exist, execute an
  unknown instruction, or stop at a breakpoint. It checks the kind and the address, repairs registers and memory, and
  lets them go on. Several threads stop at once. The watcher ends, the program is ended, and the loan ends while
  threads are stopped.
- The random programs use the new calls, and the test without memory covers them.

## Open questions

- Stopping a thread that does nothing wrong, and going on for one instruction.
- Breakpoints that a debugger sets. Programs share the memory for their code, so the debugger needs a copy of its own
  of this page first.
