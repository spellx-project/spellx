# SpellX

SpellX is an operating system kernel for ARM and RISC-V devices, written in Rust.

> **Status:** early development. The kernel boots on QEMU `virt` for AArch64 and RISC-V and prints to a serial console. Interfaces, layout and plans in this repository will change.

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
- **Drivers:** written in Rust from datasheets and public documentation. There is no C driver compatibility layer. Drivers are safe, asynchronous and bind to devices through devicetree compatible strings.

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for details.

## Supported architectures

| Architecture | Target | Status |
|---|---|---|
| AArch64 | QEMU `virt` | Boots |
| RISC-V (RV64GC) | QEMU `virt` | Boots |

Physical boards are added once the QEMU targets boot and pass CI.

## Repository layout

```
framework/                       Core framework, the only crate allowed to use unsafe code
kernel/                          Kernel services and the bare-metal binary
class/<class>/                   Driver class traits, for example class/serial/
drivers/<class>/<name>/          One crate per driver, for example drivers/serial/pl011/
chips/                           SoC descriptions: drivers, clocks, pins and power domains
devices/<board>/                 Board device.toml and devicetree
idl/                             Interface definitions and code generator (placeholder)
docs/drivers/<class>/<name>.md   Per-driver documentation
scripts/                         QEMU boot scripts
```

## Building

Requirements: a Rust toolchain (pinned in `rust-toolchain.toml`), `dtc` and QEMU.

```sh
cargo build --workspace --target aarch64-unknown-none
cargo build --workspace --target riscv64gc-unknown-none-elf
```

## Testing

Host tests run on the host target and use the framework's fakes instead of hardware:

```sh
cargo test --workspace --exclude spellx-kernel
```

Lint and format checks:

```sh
cargo fmt --all --check
cargo clippy --workspace --lib --bins --target aarch64-unknown-none
cargo clippy --workspace --lib --bins --target riscv64gc-unknown-none-elf
```

Boot tests build the kernel and run it in QEMU, checking the serial output:

```sh
scripts/run-qemu-aarch64.sh
scripts/run-qemu-riscv64.sh
```

## Roadmap

1. Boot on QEMU for both architectures and print to a serial console. Done: both targets boot, with safe asynchronous serial drivers behind the first driver class.
2. Memory management, interrupts and timers.
3. Handles, channels and the first userspace process.
4. An interactive shell.
5. Linux compatibility layer, validated against BusyBox and LTP.
6. Power management and public benchmarks against Linux.
7. First physical boards.

Milestone 1 adds the driver framework: device and driver descriptions, build-time driver tables and probe ordering, framework MMIO and interrupt abstractions, host fakes, and serial drivers for PL011 and NS16550.

## Contributing

The project is not yet accepting large contributions. Issues with questions and design feedback are welcome.

Commits must be signed off under the [Developer Certificate of Origin](https://developercertificate.org/) (`git commit -s`).

## License

- Kernel, framework and drivers: GPL-2.0-only
- IDL, SDK and client libraries: MIT OR Apache-2.0

Each source file carries an SPDX license identifier. See [`LICENSES/`](LICENSES/) for the full texts.
