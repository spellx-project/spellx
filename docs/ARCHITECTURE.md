# Architecture

This document describes the intended design of SpellX. Most of it is not implemented yet. When the code and this document disagree, the code is right and this document must be fixed.

## Overview

SpellX is a framekernel written in Rust for AArch64 and RV64 systems.

All kernel components run in one address space, as in a monolithic kernel. Unlike a monolithic kernel, only one crate, `framework`, may contain `unsafe` code. Every other crate, drivers included, is compiled with `#![forbid(unsafe_code)]` and talks to hardware only through safe abstractions the framework provides.

This keeps the cost of a monolithic kernel (no context switch between subsystems) while limiting the code that has to be trusted to a small, reviewable core.

## Layers

| Layer | Crate or directory | Responsibility |
|---|---|---|
| Framework | `framework/` | Boot, page tables, interrupts, MMIO, DMA, CPU-local data, the only `unsafe` code |
| Kernel | `kernel/` | Scheduler, memory manager, handles, IPC, syscall ABIs |
| Driver classes | `class/` | Traits every driver of a kind implements: display, input, storage, network |
| Chips | `chips/` | Drivers and support shared by all boards with a given SoC |
| Devices | `devices/<name>/` | One board: its `device.toml`, devicetree and board-specific glue |
| IDL | `idl/` | Interface definitions and the generator for kernel traits, client libraries and docs |

## Handles

Every kernel object is reached through a handle: a process-local, typed reference with a set of rights. There are no global names. A process can only use the objects it was given.

Handles can be duplicated with fewer rights and transferred over channels. Rights can be reduced, never raised.

## IPC

- **Channels** carry messages. A message holds bytes and handles.
- **Rings** are shared-memory queues for submissions and completions, used for I/O and event delivery.
- The native ABI is asynchronous. A blocking call is a submission followed by a wait.
- Data copied from userspace is copied first and validated after, so it cannot change between the check and the use.

## System call ABIs

SpellX has two ABIs:

1. **Native:** handles, channels and rings, described in the IDL.
2. **Linux compatibility:** a separate kernel module that implements Linux system calls on top of native objects, so unmodified Linux programs can run.

## Scheduling

The scheduler is energy-aware and supports heterogeneous CPU clusters. CPU capacities and the energy model are read from the devicetree. Tasks are placed on the cluster that meets their demand at the lowest energy cost.

## Power management

Devices are off by default.

- A driver holds clock, regulator and power-domain handles for as long as it needs the hardware.
- When the last handle is released, the framework gates the resource.
- Wakeups come from named wake sources, so every wakeup can be attributed.
- Power-up and power-down order follows the dependency graph from the devicetree.

System states: Active, Idle, Doze, Suspend, Off.
Device states: On, Idle, Retention, Off.

## Adding a device

1. If the SoC is new, add its shared support under `chips/<soc>/`.
2. Create `devices/<name>/` with a `device.toml` and the board's devicetree.
3. Implement only what is specific to the board. Everything else comes from `chips/` and `class/`.

## Testing

- Every change is built and tested in QEMU in CI for both architectures.
- Only builds that pass CI are tested on physical hardware.
- Power regressions are tracked through idle residency and wakeup counts.
