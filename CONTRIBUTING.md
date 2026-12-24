# Contributing to SpellX

SpellX is in early development. Design feedback and questions are welcome as issues. Please open an issue before starting large changes.

## Building

Install the toolchain pinned in `rust-toolchain.toml` and `dtc` (the `device-tree-compiler`
package), then pass the board feature for the target:

```sh
cargo build --workspace --exclude bootimg --exclude idl --target aarch64-unknown-none --features spellx-kernel/qemu-virt-aarch64
cargo build --workspace --exclude bootimg --exclude idl --target riscv64gc-unknown-none-elf --features spellx-kernel/qemu-virt-riscv64
```

Before sending a change, run:

```sh
cargo fmt --all --check
cargo clippy --workspace --lib --bins --exclude bootimg --exclude idl --target aarch64-unknown-none --features spellx-kernel/qemu-virt-aarch64
cargo clippy --workspace --lib --bins --exclude bootimg --exclude idl --target riscv64gc-unknown-none-elf --features spellx-kernel/qemu-virt-riscv64
cargo clippy --workspace --all-targets --exclude spellx-kernel --features framework/test-support
cargo test --workspace --exclude spellx-kernel
scripts/check-unsafe.sh
scripts/check-wording.sh
scripts/check-quirks.sh
scripts/check-idl.sh
```

Boot tests build the kernel and run it in QEMU:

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

For the Galaxy A30s build and boot image, see [`docs/devices/galaxy-a30s.md`](docs/devices/galaxy-a30s.md).

## Code rules

- Only crates under `framework/` may contain `unsafe` code, and each must be allowlisted by directory prefix in `ci/unsafe-allowlist`. `scripts/check-unsafe.sh` enforces this.
- Every source file starts with an SPDX license identifier, for example `// SPDX-License-Identifier: GPL-2.0-only`.
- Comments explain why, not what. Do not leave commented-out code.
- Do not copy code from other kernels. Use datasheets, specifications and public documentation, and describe the source in the commit message.
- Driver metadata uses `[[match]]` entries for devicetree compatible strings or bus IDs, and `[[quirks]]` entries with `name`, `documentation`, `test` and exactly one selector, `ids` or `family`.
- Kernel driver crates are optional and selected by board features such as `qemu-virt-aarch64` and `qemu-virt-riscv64`.
- Internal interfaces and the IDL are unstable before 1.0. Breaking changes need a short RFC in `docs/rfc/` from `docs/rfc/0000-template.md` and must mark the RFC number in the commit message.

## Design notes

- **Discovery:** SoC devices bind through the devicetree at build time. USB and PCIe will enumerate at runtime once the bus cores exist.
- **Buses:** bus cores are their own layer under `bus/`, with separate crates for controller and device drivers and framework-owned DMA buffers.
- **GPU:** `class/gpu/` defines the interface. Kernel GPU drivers cover memory, DMA, submission, scheduling and sync; userspace gets GPU buffers only as handles, never MMIO or DMA control.
- **Framekernel:** one address space, with all `unsafe` and hardware primitives wrapped in typed framework objects. Everything else is safe Rust using only the objects it is given.

See [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) for details.

## Commits

- One logical change per commit.
- Subject line: `area: short description`, under 72 characters, for example `framework: add aarch64 exception vectors`.
- The body explains what changed and why.
- Mark the RFC number for breaking changes.

## Developer Certificate of Origin

Every commit must be signed off, certifying that you have the right to submit it under the project's licenses, as described in the [Developer Certificate of Origin](https://developercertificate.org/):

```sh
git commit -s
```

## Licensing

- Kernel, framework and drivers: GPL-2.0-only
- IDL, SDK and client libraries: MIT OR Apache-2.0

Contributions are accepted under the license of the directory they are made in.
