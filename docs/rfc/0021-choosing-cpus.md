<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0021: Choosing CPUs

## Summary

A thread can say on which CPUs it may run, and look up how fast each one is. Interrupts of a device arrive at the
CPU whose task waits for them.

## Motivation

The scheduler moves threads to where there is time for them. Sometimes the program knows better: threads that
share much data are faster in one cluster, a background job should stay away from the fast CPUs, and a
measurement is worth nothing if the thread moves in the middle of it.

With interrupts it was the other way round, all of them arrived at one CPU. Work for a device that ran somewhere
else needed a second interrupt to get there, and one CPU did everything for all disks.

## Breaking changes

None for programs. Drivers of interrupt controllers get a new function, `set_target`, and `enable` does not
choose a CPU any more. The framework always calls the first one before the second.

## Design

### Threads

| Number | Name | Arguments | Returns |
|---|---|---|---|
| 35 | `thread_cpus` | `cpus`: a bit for each CPU | what was allowed before, which CPUs there are |
| 36 | `cpu_info` | `cpu` | how fast it is, its cluster |

`thread_cpus` is about the calling thread. It may run on the CPUs whose bit is set, and on no other. If it is on
another one, it has left it when the call returns. Bits for CPUs that do not exist do no harm, so `ALL_CPUS`
removes the limit. The call fails with `ERR_INVALID_ARGUMENT` if none of the CPUs exists.

A program starts with all CPUs, and a new thread with those of the thread that starts it.

`cpu_info` compares CPUs with each other: 1024 is the fastest that there can be. CPUs in the same cluster share a
cache. It fails with `ERR_NOT_FOUND` for a CPU that does not exist.

Neither needs a right. A share counts on each CPU by itself, so a group gets no more on the CPUs that it has
chosen than it would get there anyway.

If a thread has reserved time on a CPU that it does not allow any more, the time moves to another one. If no other
has room, the call fails and nothing changes.

### Interrupts

A task of the kernel stays on the CPU where it was started. When it waits for an interrupt, the framework sends
the line to this CPU before it enables it. So whoever starts a driver chooses the CPU for its interrupts too, and
no driver has to think of it.

The kernel uses this for disks: each one has a CPU of its own, as long as there are enough.

- **GICv2** has a byte with a bit for each CPU for every line. If the bit of a CPU is not known, the line stays with
  the first one.
- **GICv3** has a register with the affinity of the CPU for every line.
- **The PLIC** has a list of enabled lines for each CPU. The driver keeps in mind which list a line is in, so that
  it is never in two. A CPU completes what it has claimed, although the line may belong to another one by then.

## Alternatives

- **A set of CPUs for a group.** It would let whoever starts a program limit it. It can come on top, as another
  limit of `group_limit`.
- **A call that asks for "the fast ones".** The kernel would have to know what the program means by that. With
  `cpu_info`, it can choose for itself.
- **Spreading interrupts evenly**, as `irqbalance` does. It sees numbers and not who needs the data. The task
  that waits is the best answer.

## Drawbacks

- A thread that allows a single CPU waits while others are idle. That is what it has asked for.
- A program can find out which kind of CPU a device has. It can do this today by measuring.
- A disk with much work keeps its own CPU busy, and nobody moves the disk.

## Migration

None.

## Testing

- On the host: the registers of all three controllers, and a line that moves while it is completed.
- In the selftest, the kernel counts how often a thread runs on a CPU that it does not allow, in all programs, and
  the count has to stay 0. Threads change their CPUs at random while they sleep and wake each other. Each disk has to
  interrupt its own CPU.

## Open questions

- What happens to a thread whose only CPU is switched off.
