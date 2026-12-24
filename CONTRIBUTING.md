# Contributing to SpellX

SpellX is in early development. Design feedback and questions are welcome as issues. Please open an issue before starting large changes.

## Building

Install the toolchain pinned in `rust-toolchain.toml` and `dtc` (the `device-tree-compiler`
package), then pass the board feature for the target:

```sh
cargo build --workspace --exclude bootimg --exclude idl --target aarch64-unknown-none --features spellx-kernel/qemu-virt-aarch64
cargo build --workspace --exclude bootimg --exclude idl --target riscv64gc-unknown-none-elf --features spellx-kernel/qemu-virt-riscv64
```

Before sending a change, run the checks in [`docs/testing.md`](docs/testing.md). It also explains the tests in QEMU.

[`docs/writing-a-driver.md`](docs/writing-a-driver.md) and [`docs/adding-a-board.md`](docs/adding-a-board.md) show the way from an empty folder to a tested driver or board.

For the Galaxy A30s build and boot image, see [`docs/devices/galaxy-a30s.md`](docs/devices/galaxy-a30s.md).

## Code rules

[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) explains the design behind these rules.

- Only crates under `framework/` may contain `unsafe` code, and each must be allowlisted by directory prefix in `ci/unsafe-allowlist`. `scripts/check-unsafe.sh` enforces this.
- Every source file starts with an SPDX license identifier, for example `// SPDX-License-Identifier: GPL-2.0-only`.
- Comments explain why, not what. Do not leave commented-out code.
- Drivers return errors. They do not use `panic!`, `unwrap`, `expect` or slice indexing.
- Do not copy code from other kernels. Use datasheets, specifications and public documentation, and describe the source in the commit message.
- Driver metadata uses `[[match]]` entries for devicetree compatible strings or bus IDs, and `[[quirks]]` entries with `name`, `documentation`, `test` and exactly one selector, `ids` or `family`.
- Kernel driver crates are optional and selected by board features such as `qemu-virt-aarch64` and `qemu-virt-riscv64`.
- Internal interfaces and the IDL are unstable before 1.0. Breaking changes need a short RFC in `docs/rfc/` from `docs/rfc/0000-template.md` and must mark the RFC number in the commit message.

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
