# Contributing to SpellX

Questions and opinions on the design are welcome as issues. Please open one before you start a large
change, so that nobody works for nothing.

[docs/README.md](docs/README.md) shows where to find what. For a new
[driver](docs/writing-a-driver.md), a new [board](docs/adding-a-board.md) and a new
[program](docs/writing-a-program.md) there are guides.

## Building

You need [rustup](https://rustup.rs), which installs the version of Rust in `rust-toolchain.toml` by
itself, and `dtc`. A kernel is always built for one board, which is a feature:

```sh
cargo build -p spellx-kernel --target aarch64-unknown-none --features qemu-virt-aarch64
cargo build -p spellx-kernel --target riscv64gc-unknown-none-elf --features qemu-virt-riscv64
```

The boards are the folders in `devices/`. The programs are built and packed together with the kernel.

## Before you send a change

```sh
scripts/check.sh
scripts/run-qemu-selftest.sh aarch64
scripts/run-qemu-selftest.sh riscv64
```

[Testing](docs/testing.md) says which other scripts to run for which change, and what to do if one of
them fails.

## Code

- **Unsafe code** is allowed only in `framework/`. All other crates start with
  `#![forbid(unsafe_code)]`. Every unsafe block says in a `SAFETY` comment why it is sound.
- **Drivers** return errors. They contain no `panic!`, `unwrap`, `expect` or index that can be out of
  range, and they reach hardware only through `MmioRegion`, `Irq` and the types for DMA.
- **Data from outside** is checked before it is used. That is everything that comes from programs,
  devices, disks and the devicetree.
- **Comments** say why, not what. There is no code in comments.
- **Other kernels.** Do not copy code from them. Work from datasheets and specifications, and name them.
- **Dependencies.** The kernel, the framework and the drivers have none. A new one anywhere else needs a
  reason in the commit message.
- **Licence.** Every file starts with an SPDX line: `GPL-2.0-only`, or `MIT OR Apache-2.0` in `idl/`.
- **Documentation** changes in the same commit as the code that it describes. Write short sentences, and
  only what a reader needs. The tests compare numbers, links and names with the code.
- **Interfaces** inside the kernel, system calls and the IDL may change before 1.0. A change that breaks
  users needs an [RFC](docs/rfc/README.md).

## Commits

- One change per commit, and every commit builds.
- The first line is `area: what it does`, shorter than 72 characters, for example
  `drivers: add PL011 serial driver`.
- The text below says what changed and why. If there is an RFC, it names the number.
- Sign off with `git commit -s`. With this you state that you may submit the change under the licence of
  the files, as the [Developer Certificate of Origin](https://developercertificate.org/) puts it.

## Licences

The kernel, the framework and the drivers are GPL-2.0-only. The interface definitions in `idl/` and
libraries for programs outside this repository are MIT OR Apache-2.0. A contribution has the licence of
the folder that it goes to.

Please report security problems in private, see [SECURITY.md](SECURITY.md).
