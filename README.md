# SpellX

SpellX is an operating system kernel for ARM and RISC-V devices, written in Rust.

> **Status:** early development. The kernel boots on QEMU `virt` for AArch64 and RISC-V at EL1 and S-mode, initialises frame and page-table memory, runs an interrupt-driven executor with tickless timers and serial, reports faults to the console and ramoops, and passes timer, echo, allocation and text-write selftests. The Galaxy A30s board description, `galaxy-a30s` kernel feature, boot image tooling and bench scripts are in the tree; the board has not been validated on physical hardware. Interfaces, layout and plans in this repository will change.

## Goals

- **Performance:** low latency and fast boot on mobile and embedded hardware.
- **Power efficiency:** devices stay off unless a driver holds them on. Idle is the default state.
- **Portability:** a new board is one directory and a description file.
- **Maintainability:** small, readable code with documentation kept next to it.
- **Compatibility:** a native ABI, plus a Linux compatibility layer for existing programs.

## Architecture

SpellX is a framekernel. The kernel runs in a single address space, and all `unsafe` code is confined to the framework. The framework wraps every hardware and memory primitive in typed objects, and everything above it, drivers included, is written in safe Rust and uses only the objects it is given. Framework `unsafe` may be split across multiple crates under `framework/`, each listed in `ci/unsafe-allowlist` and checked by CI.

- **Capabilities:** the native ABI is built on typed handles instead of file descriptors.
- **IPC:** channels carry messages and handles. Events are delivered through shared-memory rings, and the native ABI is asynchronous throughout.
- **Interface definitions:** kernel traits, client libraries and documentation are generated from one IDL. Interfaces are unstable before 1.0, and breaking changes require an RFC in `docs/rfc/`.
- **Linux compatibility:** a separate module implements the Linux syscall ABI.
- **Scheduling:** energy-aware, with heterogeneous CPU topologies and energy models read from the devicetree.
- **Drivers:** written in Rust from datasheets and public documentation. There is no C driver compatibility layer. Drivers are safe, asynchronous and bind to devices through `[[match]]` entries on devicetree compatible strings or bus IDs. Quirks are declared in `[[quirks]]` metadata and must be documented and tested.
- **Discovery and buses:** SoC devices bind through the devicetree at build time. USB and PCIe will enumerate at runtime later through separate bus cores under `bus/`, with controller and device drivers in separate crates.
- **GPU:** `class/gpu/` is the kernel interface. Kernel GPU drivers cover memory, DMA ownership, submission, scheduling and sync. Userspace GPU drivers get buffers only as handles, never MMIO or DMA control, and the GPU MMU confines device access.

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for details.

## Supported architectures

| Architecture | Target | Status |
|---|---|---|
| AArch64 | QEMU `virt` | Boots |
| RISC-V (RV64GC) | QEMU `virt` | Boots |
| AArch64 | Samsung Galaxy A30s (Exynos 7904) | Board and boot image tooling in tree; not hardware-validated |

The Galaxy A30s is the first physical board target. Its build, image checks and bench scripts do not require a phone or Heimdall, but physical boot has not been validated yet.

## Repository layout

```
framework/                       Core framework, the only place allowed to use unsafe code
kernel/                          Kernel services and the bare-metal binary
class/<class>/                   Driver class traits, for example class/serial/
drivers/<class>/<name>/          One crate per driver, for example drivers/serial/pl011/
bus/                             Future bus cores such as usb-core and pci-core (placeholder)
chips/                           SoC descriptions: drivers, clocks, pins and power domains
devices/<board>/                 Board device.toml and devicetree
tools/metadata/                  driver.toml and device.toml validation and driver table generation
tools/bootimg/                   Android boot image builder/inspector and arm64 Image header validation
idl/                             Interface definitions and code generator (placeholder)
docs/drivers/<class>/<name>.md   Per-driver documentation
docs/framebuffer.md              simple-framebuffer text console
docs/rfc/                        RFCs for breaking changes and the RFC template
scripts/                         QEMU boot scripts, A30s bench scripts and CI checks
```

## Building

Requirements: a Rust toolchain (pinned in `rust-toolchain.toml`), `dtc` and QEMU. Driver crates are selected by board feature, so pass the feature for the target:

```sh
cargo build --workspace --exclude bootimg --target aarch64-unknown-none --features spellx-kernel/qemu-virt-aarch64
cargo build --workspace --exclude bootimg --target riscv64gc-unknown-none-elf --features spellx-kernel/qemu-virt-riscv64
```

The Galaxy A30s build uses its own board feature and takes the kernel physical base from `devices/galaxy-a30s/device.toml`. Build the kernel and validate the arm64 Image header and Android boot v0 image without a phone:

```sh
cargo build --workspace --exclude bootimg --target aarch64-unknown-none --features spellx-kernel/galaxy-a30s
cargo run -p bootimg -- validate-kernel target/aarch64-unknown-none/debug/spellx
scripts/a30s-boot-image.sh
cargo run -p bootimg -- check --require-kernel-header target/a30s/boot.img
```

See [`docs/devices/galaxy-a30s.md`](docs/devices/galaxy-a30s.md) for the device guide and [`tools/bootimg/README.md`](tools/bootimg/README.md) for the image tool.

## Testing

Host tests run on the host target and use the framework's fakes instead of hardware:

```sh
cargo test --workspace --exclude spellx-kernel
```

Lint and format checks:

```sh
cargo fmt --all --check
cargo clippy --workspace --lib --bins --exclude bootimg --target aarch64-unknown-none --features spellx-kernel/qemu-virt-aarch64
cargo clippy --workspace --lib --bins --exclude bootimg --target aarch64-unknown-none --features spellx-kernel/galaxy-a30s
cargo clippy --workspace --lib --bins --exclude bootimg --target riscv64gc-unknown-none-elf --features spellx-kernel/qemu-virt-riscv64
cargo clippy --workspace --all-targets --exclude spellx-kernel --features framework/test-support
scripts/check-unsafe.sh
scripts/check-wording.sh
scripts/check-quirks.sh
```

Host tests include `tools/metadata` schema tests and `tools/bootimg` tests for boot image parsing, building, arm64 Image header validation and the A30s scripts. CI also compiles every `devices/*/devicetree.dts` with `dtc` and checks the built Galaxy A30s boot image, without requiring a phone or Heimdall.

Boot tests build the kernel and run it in QEMU, checking the serial output:

```sh
scripts/run-qemu-aarch64.sh
scripts/run-qemu-aarch64-relocated.sh
scripts/run-qemu-probe.sh
scripts/run-qemu-riscv64.sh
scripts/run-qemu-selftest.sh aarch64
scripts/run-qemu-selftest.sh riscv64
scripts/run-qemu-selftest-wx.sh aarch64
scripts/run-qemu-selftest-wx.sh riscv64
```

## Roadmap

1. Boot on QEMU for both architectures and print to a serial console. Done: both targets boot, with safe asynchronous serial drivers behind the first driver class.
2. Framework hardening and boot support: checked MMIO with typed registers, boot context from both board backends, required-device handling, panic console and pstore ramoops records, and validated driver metadata with `[[match]]` and `[[quirks]]` schemas. Done for the QEMU boards.
3. Memory management, interrupts and timers.
4. Handles, channels and the first userspace process.
5. An interactive shell.
6. Linux compatibility layer, validated against BusyBox and LTP.
7. Power management and public benchmarks against Linux.
8. First physical boards. The Galaxy A30s board description, kernel feature, GIC-400 and S3C2410 watchdog drivers, PSCI reset and CPU parking, framebuffer text console, boot image tool, bench scripts and CI image checks are in the tree; the board still needs hardware validation.

The driver framework provides device and driver descriptions, build-time driver tables and probe ordering, framework MMIO and interrupt abstractions, host fakes, serial drivers for PL011 and NS16550, interrupt controllers for GICv2, GICv3 and PLIC, an S3C2410 watchdog driver, PSCI support and a simple-framebuffer text console.

## Contributing

The project is not yet accepting large contributions. Issues with questions and design feedback are welcome.

Commits must be signed off under the [Developer Certificate of Origin](https://developercertificate.org/) (`git commit -s`).

## License

- Kernel, framework and drivers: GPL-2.0-only
- IDL, SDK and client libraries: MIT OR Apache-2.0

Each source file carries an SPDX license identifier. See [`LICENSES/`](LICENSES/) for the full texts.
