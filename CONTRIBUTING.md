# Contributing to SpellX

SpellX is in early development. Design feedback and questions are welcome as issues. Please open an issue before starting large changes.

## Building

Install the toolchain pinned in `rust-toolchain.toml` and `dtc` (the `device-tree-compiler`
package), then:

```sh
cargo build --workspace --target aarch64-unknown-none
cargo build --workspace --target riscv64gc-unknown-none-elf
```

Before sending a change, run:

```sh
cargo fmt --all --check
cargo clippy --workspace --lib --bins --target aarch64-unknown-none
cargo clippy --workspace --lib --bins --target riscv64gc-unknown-none-elf
cargo test --workspace --exclude spellx-kernel
```

## Code rules

- Only the `framework` crate may contain `unsafe` code.
- Every source file starts with an SPDX license identifier, for example `// SPDX-License-Identifier: GPL-2.0-only`.
- Comments explain why, not what. Do not leave commented-out code.
- Do not copy code from other kernels. Use datasheets, specifications and public documentation, and describe the source in the commit message.

## Commits

- One logical change per commit.
- Subject line: `area: short description`, under 72 characters, for example `framework: add aarch64 exception vectors`.
- The body explains what changed and why.

## Developer Certificate of Origin

Every commit must be signed off, certifying that you have the right to submit it under the project's licenses, as described in the [Developer Certificate of Origin](https://developercertificate.org/):

```sh
git commit -s
```

## Licensing

- Kernel, framework and drivers: GPL-2.0-only
- IDL, SDK and client libraries: MIT OR Apache-2.0

Contributions are accepted under the license of the directory they are made in.
