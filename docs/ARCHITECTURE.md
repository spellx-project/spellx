# Architecture

This document describes the design of SpellX. The framework and driver layer are implemented; most kernel services are not yet. When the code and this document disagree, the code is right and this document must be fixed.

## Overview

SpellX is a framekernel written in Rust for AArch64 and RV64 systems.

All kernel components run in one address space, as in a monolithic kernel. Unlike a monolithic kernel, only one crate, `framework`, may contain `unsafe` code. Every other crate, drivers included, is compiled with `#![forbid(unsafe_code)]` and talks to hardware only through safe abstractions the framework provides.

This keeps the cost of a monolithic kernel (no context switch between subsystems) while limiting the code that has to be trusted to a small, reviewable core.

## Layers

| Layer | Crate or directory | Responsibility |
|---|---|---|
| Framework | `framework/` | Boot, MMIO and interrupt resources, FDT parsing, executor, probe, logging, test fakes, the only `unsafe` code |
| Kernel | `kernel/` | Scheduler, memory manager, handles, IPC, syscall ABIs |
| Driver classes | `class/<class>/` | Traits every driver of a kind implements, for example `class/serial/` |
| Drivers | `drivers/<class>/<name>/` | One crate per driver, for example `drivers/serial/pl011/` and `drivers/serial/ns16550/` |
| Chips | `chips/` | Drivers and support shared by all boards with a given SoC |
| Devices | `devices/<name>/` | One board: its `device.toml`, devicetree and board-specific glue |
| IDL | `idl/` | Interface definitions and the generator for kernel traits, client libraries and docs |
| Driver docs | `docs/drivers/` | Per-driver notes: supported devices, registers used and hardware references |

## Drivers

### Classes and drivers

A driver class defines the interface a device kind exposes to the kernel. `class/serial/` defines the `Serial` trait: an asynchronous `write` method returning a `Future` with a `Result`. The trait is currently written by hand in the same shape the IDL will generate.

A driver lives in its own crate under `drivers/<class>/<name>/`. Each driver has a `driver.toml` that records its name, class, the devicetree `compatible` strings it binds to, the resources it needs (`mmio`, `irq`) and the hardware documents it was written from. The PL011 and NS16550 serial drivers implement `Serial` for `arm,pl011`/`arm,primecell` and `ns16550a`/`ns16550` respectively. Per-driver documentation lives in `docs/drivers/`.

Drivers are safe Rust. They do not use `unsafe`, `panic!`, `unwrap`, `expect` or slice indexing. Every failure is returned as an error. Hardware is accessed only through the framework's safe `MmioRegion` and `Irq` handles, which are passed to the driver at probe time.

### Devicetree binding and board description

A board is described by `devices/<name>/device.toml` and a devicetree source file. The devicetree lists the devices present on the board with their MMIO regions, interrupts and `compatible` strings. `device.toml` names the board and architecture, points at the devicetree, and can override driver bindings or disable individual drivers with `disabled_drivers` and `[overrides]`.

At build time the device description and driver descriptions are combined into a static driver table. Matches are made on the devicetree `compatible` strings, probe order is derived from the devicetree dependency graph, and a dependency cycle is reported as a build error rather than discovered at runtime.

### Framework support

The framework provides the parts drivers and tests rely on:

- **FDT:** parses the board devicetree into device nodes with compatible strings, MMIO regions and interrupts.
- **Resources:** `MmioRegion` for typed register access and `Irq` for interrupt lines. Drivers receive them from `probe`; missing resources are reported as driver errors.
- **Probe:** matches devices to drivers and creates each driver with its resources.
- **Executor:** runs the futures returned by asynchronous driver methods.
- **Log:** a fixed error buffer for probe failures, flushed to the serial console once a console driver probes.
- **Fakes:** in-memory MMIO and interrupt stand-ins enabled with the `test-support` feature, so drivers can be tested on the host without hardware.

### Testing

Driver and framework logic is tested on the host with `cargo test --workspace --exclude spellx-kernel`. These tests run against the framework fakes and never touch real hardware.

Boot tests build the kernel for each architecture and run it in QEMU: `scripts/run-qemu-aarch64.sh` and `scripts/run-qemu-riscv64.sh` check that the kernel reaches the serial console and prints `SpellX`.

### Toolchain

The toolchain is pinned in `rust-toolchain.toml` to the dated nightly `nightly-2026-12-19` with `rust-src`, `llvm-tools`, `rustfmt`, `clippy` and the `aarch64-unknown-none` and `riscv64gc-unknown-none-elf` targets. Workspace lints deny compiler warnings and forbid `unsafe_code`; clippy denies `panic`, `unwrap_used`, `expect_used` and `indexing_slicing`. The workspace profiles use `panic = "abort"` because the bare-metal kernel has no unwinding runtime. `.cargo/config.toml` sets no default build target so host tests build for the host while kernel builds select a bare-metal target explicitly.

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
3. Implement only what is specific to the board. Everything else comes from `chips/`, `drivers/` and `class/`.

## Testing

- Every change is built and tested on the host and booted in QEMU in CI for both architectures.
- Only builds that pass CI are tested on physical hardware.
- Power regressions are tracked through idle residency and wakeup counts.
