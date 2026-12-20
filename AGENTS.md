<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Guidelines for Agents

These rules apply to automated agents and human contributors working in this repository.

## Layout

- `framework/`: boot, MMIO, interrupts, FDT parsing, executor and other primitives. The only crate that may contain `unsafe`.
- `kernel/`: kernel services and the bare-metal binary.
- `class/<class>/`: traits shared by every driver of a kind, for example `class/serial/`.
- `drivers/<class>/<name>/`: one driver per crate, for example `drivers/serial/pl011/`.
- `chips/`: support shared by boards with the same SoC.
- `devices/<name>/`: board definitions with `device.toml` and a devicetree.
- `idl/`: interface definitions and the code generator.
- `docs/`: design documents, with driver documentation under `docs/drivers/`.

## Code rules

- Every source file starts with an SPDX license identifier: `GPL-2.0-only` for kernel, framework, drivers, chips and devices, and `MIT OR Apache-2.0` for IDL, SDK and client libraries.
- Only `framework/` may use `unsafe`. Every other crate keeps `#![forbid(unsafe_code)]`.
- Do not copy code from other kernels. Use datasheets, specifications and public documentation, and name the source in the commit message.
- Comments explain why, not what. Do not add filler comments, restate the code or leave commented-out code.
- Drivers are safe and asynchronous: methods return futures with `Result` errors. Do not use `panic!`, `unwrap`, `expect` or slice indexing; return an error instead.
- Hardware access goes through the framework's safe abstractions (`MmioRegion`, `Irq`), never through raw pointers or inline assembly.
- List any new dependency in the commit message and explain why it is needed.

## Commits

- Make small, focused commits, one logical change per commit.
- Subject line: `area: short description`, under 72 characters, for example `drivers: add PL011 serial driver`.
- The body explains what changed and why.
- Sign off every commit with `git commit -s` (Developer Certificate of Origin).
- Do not push. Leave commits local unless the user explicitly asks for a push.

## Verification

Before reporting a change as done, run and report the result of:

```sh
cargo fmt --all --check
cargo clippy --workspace --lib --bins --target aarch64-unknown-none
cargo clippy --workspace --lib --bins --target riscv64gc-unknown-none-elf
cargo test --workspace --exclude spellx-kernel
cargo build --workspace --target aarch64-unknown-none
cargo build --workspace --target riscv64gc-unknown-none-elf
scripts/run-qemu-aarch64.sh
scripts/run-qemu-riscv64.sh
```

Report any command that could not be run and why. Do not claim a check passed without running it.
