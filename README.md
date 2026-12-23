<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/spellx-readme-light.svg">
    <img src="docs/assets/spellx-readme-dark.svg" alt="SpellX. Engineered, not assembled." width="100%">
  </picture>
</p>

<p align="center">
  An operating system kernel for ARM and RISC-V devices, written in Rust.
</p>

<p align="center">
  <a href="docs/ARCHITECTURE.md">Architecture</a> ·
  <a href="docs/devices/galaxy-a30s.md">Galaxy A30s</a> ·
  <a href="CONTRIBUTING.md">Contributing</a> ·
  <a href="SECURITY.md">Security</a>
</p>

- **Safe.** All `unsafe` code lives in one framework. Drivers are safe Rust.
- **Quiet.** Designed so that hardware is off unless a driver holds it on.
- **Portable.** A new board is a folder, not a fork.

## Status

Early development. The kernel boots and passes its selftests in QEMU on AArch64 and RISC-V, and on a Samsung Galaxy A30s. There is no userspace yet, and interfaces will change.

Next: handles and channels, the first userspace process, a shell, Linux compatibility.

## Try it

You need Rust, `dtc` and QEMU.

```sh
scripts/run-qemu-aarch64.sh
scripts/run-qemu-riscv64.sh
```

## License

GPL-2.0-only for the kernel, framework and drivers. MIT OR Apache-2.0 for the IDL, SDK and client libraries.
