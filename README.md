<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/spellx-readme-light.svg">
    <img src="docs/assets/spellx-readme-dark.svg" alt="SpellX" width="100%">
  </picture>
</p>

# SpellX

SpellX is an operating system kernel for ARM and RISC-V devices, written in Rust. A device stays off unless a driver holds it on, and all `unsafe` code lives in one framework.

> **Status:** early development. SpellX boots in QEMU on AArch64 and RISC-V. It has not been validated on a physical device, there is no userspace yet, and interfaces will change.

[Try it](#try-it) · [What works](#what-works) · [How it is built](#how-it-is-built) · [Add a device](#add-a-device) · [Roadmap](#roadmap) · [Contributing](#contributing)

## Try it

You need the Rust toolchain pinned in `rust-toolchain.toml`, `dtc` and QEMU. Each script builds the kernel, boots it and checks the serial output:

```sh
scripts/run-qemu-aarch64.sh
scripts/run-qemu-riscv64.sh
```

To run the selftests inside the kernel:

```sh
scripts/run-qemu-selftest.sh aarch64
scripts/run-qemu-selftest.sh riscv64
```

## What works

| Part | QEMU `virt`, AArch64 | QEMU `virt`, RISC-V | Galaxy A30s |
|---|---|---|---|
| Boot | Yes, at EL1 | Yes, in S-mode | Image builds, not tested on the phone |
| Frame and page-table memory | Yes | Yes | Not tested |
| Interrupts | GICv3 | PLIC | GIC-400 driver, not tested |
| Executor and tickless timers | Yes | Yes | Not tested |
| Console | Serial | Serial | Framebuffer text, not tested |
| Fault reports in ramoops | Yes | Yes | Region described, not tested |
| Selftests: timer, echo, allocation, text write | Pass | Pass | Not run |

Not there yet: userspace, handles and channels, a shell, the Linux compatibility layer, USB and PCIe.

## Why another kernel

- **Power:** idle is the default state. Hardware that nobody holds on is off.
- **Safety:** drivers are safe Rust. They can only use the typed objects the framework gives them.
- **Porting:** a new board is one directory and a description file, not a fork.
- **Clarity:** small, readable code with its documentation next to it.
- **Compatibility:** a native ABI, and later a Linux layer for existing programs.

## How it is built

```mermaid
flowchart TD
    D["Drivers<br/>safe Rust"] --> H
    C["Driver classes<br/>safe Rust"] --> H
    K["Kernel services<br/>safe Rust"] --> H
    H["Typed objects: MMIO, interrupts, memory"] --> F
    F["Framework<br/>the only place for unsafe code"] --> HW["Hardware"]
```

SpellX is a framekernel. The kernel runs in a single address space, and all `unsafe` code is confined to the framework. The framework wraps every hardware and memory primitive in typed objects, and everything above it, drivers included, is written in safe Rust and uses only the objects it is given. Framework `unsafe` may be split across multiple crates under `framework/`, each listed in `ci/unsafe-allowlist` and checked by CI.

- **Capabilities:** the native ABI is built on typed handles instead of file descriptors.
- **IPC:** channels carry messages and handles. Events are delivered through shared-memory rings, and the native ABI is asynchronous throughout.
- **Interface definitions:** kernel traits, client libraries and documentation are generated from one IDL. Interfaces are unstable before 1.0, and breaking changes require an RFC in `docs/rfc/`.
- **Linux compatibility:** a separate module implements the Linux syscall ABI.
- **Scheduling:** energy-aware, with heterogeneous CPU topologies and energy models read from the devicetree.
- **Drivers:** written in Rust from datasheets and public documentation. There is no C driver compatibility layer. Drivers are safe, asynchronous and bind to devices through `[[match]]` entries on devicetree compatible strings or bus IDs. Quirks are declared in `[[quirks]]` metadata and must be documented and tested.
- **Discovery and buses:** SoC devices bind through the devicetree at build time. USB and PCIe will enumerate at runtime later through separate bus cores under `bus/`, with controller and device drivers in separate crates.
- **GPU:** `class/gpu/` is the kernel interface. Kernel GPU drivers cover memory, DMA ownership, submission, scheduling and sync. Userspace GPU drivers get buffers only as handles, never MMIO or DMA control, and the GPU MMU confines device access.

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for details. The USB, PCIe, IPC, GPU and Linux parts describe the design; they are not implemented yet.

## Add a device

A board is a folder under `devices/` with two files:

```
devices/galaxy-a30s/
  device.toml       chip, load address, crash log area, boot image layout
  devicetree.dts    the hardware blocks
```

Part of the Galaxy A30s description:

```toml
name = "galaxy-a30s"
architecture = "aarch64"
chip = "exynos7904"
devicetree = "devicetree.dts"
kernel_load_address = 0x10008000

[ramoops]
address = 0xba400000
size = 0x200000
```

Drivers bind through the `compatible` strings in the devicetree. Each one is a crate with a `driver.toml` that lists what it matches and which documents it was written from:

```toml
name = "pl011"
class = "serial"
resources = ["mmio", "irq"]

[[match]]
compatible = "arm,pl011"
```

Drivers in the tree:

| Class | Drivers | Documentation |
|---|---|---|
| Serial | PL011, NS16550 | [`docs/drivers/serial`](docs/drivers/serial) |
| Interrupts | GICv2, GICv3, PLIC | [`docs/drivers/irq`](docs/drivers/irq) |
| Watchdog | S3C2410 | [`docs/drivers/watchdog`](docs/drivers/watchdog) |

There is also PSCI support and a [text console on a simple framebuffer](docs/framebuffer.md).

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

## Contributing

Questions and design feedback are welcome as issues. The project is not yet accepting large contributions, so please open an issue before you start one. [`CONTRIBUTING.md`](CONTRIBUTING.md) lists the checks to run, and [`SECURITY.md`](SECURITY.md) says how to report a security problem.

Commits must be signed off under the [Developer Certificate of Origin](https://developercertificate.org/) (`git commit -s`).

## License

- Kernel, framework and drivers: GPL-2.0-only
- IDL, SDK and client libraries: MIT OR Apache-2.0

Each source file carries an SPDX license identifier. See [`LICENSE`](LICENSE).
