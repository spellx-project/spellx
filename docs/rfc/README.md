<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Design decisions

An RFC describes a change that breaks an interface, or a large new part of the kernel, before it is
written. It says what the alternatives were and why they lost.

An RFC is the record of a decision and is not updated when the code moves on. How things work today is
in [Architecture](../ARCHITECTURE.md) and [Programs and handles](../programs.md).

| RFC | Decision | State |
|---|---|---|
| [0001](0001-driver-metadata-and-boot-context.md) | Drivers and boards describe themselves in TOML, and registers have types | in use |
| [0002](0002-runtime-boot-base.md) | The kernel finds out where it was loaded | in use |
| [0003](0003-in-place-devicetree-walk.md) | The devicetree is read in place, and stacks have a guard page | in use |
| [0004](0004-handles-ipc-and-user-mode.md) | Programs get handles, channels and rings | in use |
| [0005](0005-interface-definition-language.md) | Messages are described in a language of their own | in use |
| [0006](0006-storage.md) | Disks, partitions and file systems | in use, without the eMMC of the phone |
| [0007](0007-program-clocks-and-timers.md) | Programs have a clock, and a ring waits for everything | in use |
| [0008](0008-ending-programs.md) | A program can end others, one by one or as a group | in use |
| [0009](0009-limits-for-groups.md) | A group has limits for memory and for the number of its programs | in use |
| [0010](0010-shares-of-the-cpus.md) | CPUs divide their time among groups | in use |
| [0011](0011-larger-rings-and-handle-tables.md) | Programs choose the size of rings, and tables grow | in use |
| [0012](0012-files-and-directories.md) | A handle for a directory is the right to what is inside | in use |
| [0013](0013-lending-handles.md) | A handle can be lent and taken back | in use |
| [0014](0014-random-numbers.md) | The kernel makes random numbers, and one call returns them | in use |
| [0015](0015-several-threads.md) | A program can have several threads | in use |
| [0016](0016-waiting-for-a-value.md) | A thread waits until a number in memory changes | in use |
| [0017](0017-a-terminal-on-the-serial-port.md) | Programs reach the serial port through a channel | in use |
| [0018](0018-priorities-of-threads.md) | Threads of a group can be more or less urgent | in use |
| [0019](0019-lending-a-priority.md) | Whoever waits for a lock lends its priority to the owner | in use |
| [0020](0020-reserved-time.md) | A thread reserves time of a CPU in every period | in use |
| [0021](0021-choosing-cpus.md) | Threads choose their CPUs, and interrupts follow the work | in use |
| [0022](0022-switching-cpus-off.md) | A program chooses which CPUs are on | in use, not tried on a device |
| [0023](0023-watching-a-program.md) | A program handles the faults of another one | in use |
| [0024](0024-calls-through-a-channel.md) | One call asks and waits for the answer, and passes the CPU on | in use |
| [0025](0025-memory-that-nobody-changes.md) | Memory is sealed before somebody else reads it | in use |
| [0026](0026-waits-that-end.md) | Every wait can have a deadline and be cancelled | in use |

## Writing one

1. Copy [the template](0000-template.md) to the next free number.
2. Keep it short. Say what breaks and what you decided against.
3. Send it together with the change, or before it if you want to hear opinions first.
4. Name the number in the body of the commit, and add a line to the table above.
