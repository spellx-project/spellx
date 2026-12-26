<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0004: Typed handles, channels and user mode

## Summary

Add a native user ABI built on typed, generation-checked handles held per
process. Processes share kernel objects through channels that carry bytes and
moved handles, start through explicit spawn with initial handles instead of
fork, and enter the kernel through numbered system calls from EL0 on AArch64
and U-mode on RV64. User buffers are copied before validation, asynchronous
submission and completion rings carry channel read operations, and each process
runs in its own W^X page tables. A user fault kills the faulting process and
leaves the kernel running.

## Motivation

The framework has memory, traps, interrupts, timers and the executor, but no
kernel interface for isolated user processes. A capability-style handle model
keeps authority explicit: a process can only name objects that were placed in
its handle table or moved to it over a channel. Numbered system calls with a
single register convention give a small stable boundary for a userspace
runtime on both architectures, and copy-then-validate avoids trusting user
pointers during argument parsing.

## Breaking changes

- The native system call ABI is added as a new interface. It is not stable
  before 1.0, so this RFC records the interface shape and the commit marks the
  addition as breaking for native ABI consumers.
- `framework/src/user_abi.rs` defines the shared constants, ring layout and
  handle encoding used by the kernel and the userspace runtime. Existing
  kernel code does not call it yet and no existing driver or board metadata
  changes.
- The kernel gains user-mode entry, per-process page tables and process
  termination on user faults. These are kernel-internal additions and do not
  change the driver, metadata or devicetree interfaces.

## Design

Each process owns a handle table of 64 slots. A handle is a 64-bit value with
the slot in the low 32 bits and a generation in the high 32 bits. Slots are
allocated from a generation-checked slab, so a stale handle fails with
`ERR_BAD_HANDLE` after slot reuse. Object types are Process, Thread,
AddressSpace, MemoryObject, ChannelEndpoint and Event/Port. Each type has a
fixed set of allowed rights bits: READ, WRITE, DUPLICATE, TRANSFER, MAP, WAIT,
SIGNAL and EXECUTE. A handle carries the rights it was granted, and
`handle_duplicate` may only reduce them. The complete rights table and ABI
reference are in `docs/system-calls.md`.

A ChannelEndpoint carries messages of at most 256 bytes and four handles, with
a queue depth of 8. `channel_write` moves listed handles out of the sender into
the receiver, invalidating the sender slots. `channel_create` returns both
endpoints. A process is created by `spawn` with up to 8 explicit initial
handles that are moved out of the parent, and its only handles are those
initial ones. There is no fork and no ambient authority. The kernel log is a
ChannelEndpoint with WRITE right.

User buffers are not dereferenced directly. The kernel validates the requested
range against the caller address space's pages, copies input buffers into
kernel memory, then validates their contents. Output is copied only after the
writable user pages have been validated. On AArch64 the kernel runs with TTBR0
cleared because ARMv8.0 has no PAN, so user pages are never accessed through
user virtual addresses from EL1. On RV64 the kernel keeps `sstatus.SUM` and
`sstatus.MXR` clear and copies through the S-mode direct map.

Each process has separate user page tables. Mappings never combine write and
execute, giving W^X. System calls enter from EL0/U-mode through a numbered
table, numbered 0 through 15 in `user_abi.rs`: exit, channel_create,
channel_write, channel_read, handle_duplicate, handle_close, handle_rights,
memory_create, memory_map, ring_enter, event_create, event_wait, event_signal,
spawn, process_wait and yield. AArch64 takes the number in `x8`, arguments in
`x0`..`x5` and returns in `x0`/`x1`. RV64 takes the number in `a7`, arguments
in `a0`..`a5` and returns in `a0`/`a1`.

Asynchronous channel reads use a shared ring with a 64-byte header, 8
submission entries of 48 bytes and 8 completion entries of 64 bytes. The
submission opcode `CHANNEL_READ` names a channel handle and output buffer, and
the completion reports status, byte count and up to four received handles.
`ring_enter` consumes pending submissions, blocks while a submitted channel
read has no message, and returns the available completion count. Channel read
completions are the completion path described in `docs/rings.md`.

A user fault, including a bad user pointer that cannot be translated or a
permission fault, kills the faulting process, logs one line and returns control
to the kernel. The kernel does not panic and keeps running.

## Alternatives

- A Unix file descriptor namespace was rejected because descriptors are
  per-process integers with no per-object rights, no generation check and a
  global meaning that obscures authority.
- `fork` was rejected because duplicating an address space and handle table
  creates implicit authority and copying state that a capability model can
  pass explicitly. Spawn with explicit initial handles makes the child's
  authority visible at creation.
- Ambient authority, such as looking up named objects globally or inheriting
  every kernel object, was rejected because it lets a process reach objects it
  was never granted.
- Direct validation of user pointers before copying was rejected because the
  contents could change between validation and use and because ARMv8.0 lacks
  PAN. Copying into kernel memory first, then validating contents, closes that
  window. RISC-V copies through the direct map with SUM and MXR clear.

## Drawbacks

Handle tables are bounded at 64 entries and channels at 8 queued messages, so
programs must close handles and drain channels to avoid `ERR_NO_SPACE`. Copying
messages through kernel memory costs a copy per send and receive, and the ring
has fixed capacities of 8 submissions and 8 completions. There is no demand
paging, no fork and no file descriptor compatibility layer yet, so existing
POSIX-style programs cannot run unchanged.

## Migration

New userspace code uses the handle and system call reference in
`docs/system-calls.md` and the constants in `framework/src/user_abi.rs`. Existing
kernel code keeps using the framework objects directly. No driver, board or
metadata source changes.

## Testing

Host tests cover the user ABI ring helpers and the generation-checked slab,
including stale handle rejection. Bare-metal builds and clippy run for
AArch64 and RV64. QEMU runs exercise user-mode entry, channel send and receive
with moved handles, duplicate rights reduction, event wait and signal, spawn
with initial handles, ring channel read completion and process termination on
a user fault while the kernel continues to run.

## Open questions

None for this change. Demand paging and a userspace runtime package manager
are future work.
