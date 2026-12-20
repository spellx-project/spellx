# SpellX

SpellX is an operating system kernel for ARM and RISC-V devices, written in Rust.

> **Status:** early development. The kernel does not boot yet. Interfaces, layout and plans in this repository will change.

## Goals

- **Performance:** low latency and fast boot on mobile and embedded hardware.
- **Power efficiency:** devices stay off unless a driver holds them on. Idle is the default state.
- **Portability:** a new board is one directory and a description file.
- **Maintainability:** small, readable code with documentation kept next to it.
- **Compatibility:** a native ABI, plus a Linux compatibility layer for existing programs.

## Architecture

SpellX is a framekernel. The kernel runs in a single address space, while all `unsafe` code is confined to a small framework crate. Everything above it, drivers included, is written in safe Rust.

- **Capabilities:** the native ABI is built on typed handles instead of file descriptors.
- **IPC:** channels carry messages and handles. Events are delivered through shared-memory rings, and the native ABI is asynchronous throughout.
- **Interface definitions:** kernel traits, client libraries and documentation are generated from one IDL.
- **Linux compatibility:** a separate module implements the Linux syscall ABI.
- **Scheduling:** energy-aware, with heterogeneous CPU topologies and energy models read from the devicetree.
- **Drivers:** written in Rust from datasheets and public documentation. There is no C driver compatibility layer.

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for details.

## Supported architectures

| Architecture | Target | Status |
|---|---|---|
| AArch64 | QEMU `virt` | Planned |
| RISC-V (RV64GC) | QEMU `virt` | Planned |

Physical boards are added once the QEMU targets boot and pass CI.

## Repository layout

```
framework/   Core framework, the only crate allowed to use unsafe code
kernel/      Kernel services built on the framework
class/       Driver class interfaces (display, input, storage, ...)
chips/       Shared support for SoCs
devices/     Board definitions, one directory per device
idl/         Interface definitions and code generator
docs/        Design documents
```

## Building

Requirements: a Rust toolchain (pinned in `rust-toolchain.toml`) and QEMU.

```sh
cargo build --target aarch64-unknown-none
cargo build --target riscv64gc-unknown-none-elf
```

## Roadmap

1. Boot on QEMU for both architectures and print to a serial console.
2. Memory management, interrupts and timers.
3. Handles, channels and the first userspace process.
4. An interactive shell.
5. Linux compatibility layer, validated against BusyBox and LTP.
6. Power management and public benchmarks against Linux.
7. First physical boards.

## Contributing

The project is not yet accepting large contributions. Issues with questions and design feedback are welcome.

Commits must be signed off under the [Developer Certificate of Origin](https://developercertificate.org/) (`git commit -s`).

## License

- Kernel, framework and drivers: GPL-2.0-only
- IDL, SDK and client libraries: MIT OR Apache-2.0

Each source file carries an SPDX license identifier. See [`LICENSES/`](LICENSES/) for the full texts.
