<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Guidelines for Agents

These rules apply to automated agents and human contributors working in this repository.

## Layout

- `framework/`: boot, MMIO, interrupts, FDT parsing, executor and other primitives. The only directory that may contain `unsafe`. The programs in `framework/userspace/` belong to it.
- `kernel/`: kernel services and the bare-metal binary.
- `class/<class>/`: traits shared by every driver of a kind, for example `class/serial/`.
- `drivers/<class>/<name>/`: one driver per crate, for example `drivers/serial/pl011/`.
- `bus/`: bus cores, one crate each, for example `bus/virtio/`. Controller and device drivers on a bus are separate crates with explicit dependencies.
- `storage/`: partitions and file systems. Everything they read is untrusted input.
- `chips/`: support shared by boards with the same SoC.
- `devices/<name>/`: board definitions with `device.toml` and a devicetree.
- `tools/metadata/`: host crate that parses and validates `device.toml` and `driver.toml` and generates driver tables at build time.
- `idl/`: interface definitions and the code generator.
- `docs/`: design documents. `docs/ARCHITECTURE.md` is the entry, `docs/writing-a-driver.md` and `docs/adding-a-board.md` are guides, and driver documentation is under `docs/drivers/`. Change them together with the code they describe.
- `docs/rfc/`: RFCs for breaking changes, with `0000-template.md` as the template.

## Code rules

- Every source file starts with an SPDX license identifier: `GPL-2.0-only` for kernel, framework, drivers, chips and devices, and `MIT OR Apache-2.0` for IDL, SDK and client libraries.
- Only crates under `framework/` may use `unsafe`. Each such crate must be allowlisted by directory prefix in `ci/unsafe-allowlist`, and `scripts/check-unsafe.sh` fails CI on unsafe code anywhere else. Every other crate keeps `#![forbid(unsafe_code)]`.
- Do not copy code from other kernels. Use datasheets, specifications and public documentation, and name the source in the commit message.
- Comments explain why, not what. Do not add filler comments, restate the code or leave commented-out code.
- Drivers are safe and asynchronous: methods return futures with `Result` errors. Do not use `panic!`, `unwrap`, `expect` or slice indexing; return an error instead.
- Hardware access goes through the framework's safe abstractions (`MmioRegion`, `Irq`), never through raw pointers or inline assembly.
- Driver bindings use `[[match]]` entries in `driver.toml`, either a devicetree `compatible` string or bus IDs (`bus`, `vendor`, `product`, `class`). Driver quirks use `[[quirks]]` entries with `name`, `documentation`, `test` and exactly one selector, `ids` or `family`. Metadata validation lives in `tools/metadata`.
- Kernel driver crates are optional and selected by board features `qemu-virt-aarch64`, `qemu-virt-aarch64-gic-v2`, `qemu-virt-riscv64` and `galaxy-a30s`. Pass the matching board feature to build and clippy commands.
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

Before reporting a change as done, run the checks under "Before a commit" in `docs/testing.md`, and the QEMU scripts that cover the change. For anything in `framework/` or `kernel/`, these are at least:

```sh
scripts/run-qemu-selftest.sh aarch64
scripts/run-qemu-selftest.sh riscv64
scripts/run-qemu-console.sh aarch64
```

The selftest measures timing, so run it while the computer is otherwise idle and set `SELFTEST_LIGHT_LOAD=1`.

Report any command that could not be run and why. Do not claim a check passed without running it.
