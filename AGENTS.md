<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Guidelines for Agents

These rules apply to automated agents and human contributors working in this repository.

## Layout

- `framework/`: boot, MMIO, interrupts, FDT parsing, executor and other primitives. The only crate that may contain `unsafe`.
- `kernel/`: kernel services and the bare-metal binary.
- `class/<class>/`: traits shared by every driver of a kind, for example `class/serial/`.
- `drivers/<class>/<name>/`: one driver per crate, for example `drivers/serial/pl011/`.
- `bus/`: future bus cores such as `usb-core` and `pci-core`, one crate each. Controller and device drivers on a bus are separate crates with explicit dependencies.
- `chips/`: support shared by boards with the same SoC.
- `devices/<name>/`: board definitions with `device.toml` and a devicetree.
- `tools/metadata/`: host crate that parses and validates `device.toml` and `driver.toml` and generates driver tables at build time.
- `idl/`: interface definitions and the code generator.
- `docs/`: design documents, with driver documentation under `docs/drivers/`.
- `docs/rfc/`: RFCs for breaking changes, with `0000-template.md` as the template.

## Code rules

- Every source file starts with an SPDX license identifier: `GPL-2.0-only` for kernel, framework, drivers, chips and devices, and `MIT OR Apache-2.0` for IDL, SDK and client libraries.
- Only crates under `framework/` may use `unsafe`. Each such crate must be allowlisted by directory prefix in `ci/unsafe-allowlist`, and `scripts/check-unsafe.sh` fails CI on unsafe code anywhere else. Every other crate keeps `#![forbid(unsafe_code)]`.
- Do not copy code from other kernels. Use datasheets, specifications and public documentation, and name the source in the commit message.
- Comments explain why, not what. Do not add filler comments, restate the code or leave commented-out code.
- Drivers are safe and asynchronous: methods return futures with `Result` errors. Do not use `panic!`, `unwrap`, `expect` or slice indexing; return an error instead.
- Hardware access goes through the framework's safe abstractions (`MmioRegion`, `Irq`), never through raw pointers or inline assembly.
- Driver bindings use `[[match]]` entries in `driver.toml`, either a devicetree `compatible` string or bus IDs (`bus`, `vendor`, `product`, `class`). Driver quirks use `[[quirks]]` entries with `name`, `documentation`, `test` and exactly one selector, `ids` or `family`. Metadata validation lives in `tools/metadata`.
- Kernel driver crates are optional and selected by board features `qemu-virt-aarch64` and `qemu-virt-riscv64`. Pass the matching board feature to build, clippy and boot commands.
- Internal interfaces and the IDL are unstable before 1.0. A breaking change needs a short RFC in `docs/rfc/` using `docs/rfc/0000-template.md`, and the commit message must mark the RFC number.
- List any new dependency in the commit message and explain why it is needed.

## Commits

- Make small, focused commits, one logical change per commit.
- Subject line: `area: short description`, under 72 characters, for example `drivers: add PL011 serial driver`.
- The body explains what changed and why.
- Breaking changes mark the RFC number in the commit body.
- Sign off every commit with `git commit -s` (Developer Certificate of Origin).
- Do not push. Leave commits local unless the user explicitly asks for a push.

## Verification

Before reporting a change as done, run and report the result of:

```sh
cargo fmt --all --check
cargo clippy --workspace --lib --bins --exclude bootimg --exclude idl --target aarch64-unknown-none --features spellx-kernel/qemu-virt-aarch64
cargo clippy --workspace --lib --bins --exclude bootimg --exclude idl --target riscv64gc-unknown-none-elf --features spellx-kernel/qemu-virt-riscv64
cargo clippy --workspace --all-targets --exclude spellx-kernel --features framework/test-support
cargo test --workspace --exclude spellx-kernel
cargo build --workspace --exclude bootimg --exclude idl --target aarch64-unknown-none --features spellx-kernel/qemu-virt-aarch64
cargo build --workspace --exclude bootimg --exclude idl --target riscv64gc-unknown-none-elf --features spellx-kernel/qemu-virt-riscv64
scripts/check-unsafe.sh
scripts/check-idl.sh
scripts/run-qemu-aarch64.sh
scripts/run-qemu-riscv64.sh
```

Report any command that could not be run and why. Do not claim a check passed without running it.
