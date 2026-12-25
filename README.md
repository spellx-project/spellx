<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/spellx-readme-light.svg">
    <img src="docs/assets/spellx-readme-dark.svg" alt="SpellX — engineered, not assembled." width="100%">
  </picture>
</p>

# SpellX

The kernel of SpellX, an operating system of its own for ARM and RISC-V devices. It is written in Rust and is not a Linux distribution.

[Architecture](docs/ARCHITECTURE.md) · [Handles and channels](docs/handles.md) · [Write a driver](docs/writing-a-driver.md) · [Add a board](docs/adding-a-board.md) · [Testing](docs/testing.md) · [Galaxy A30s](docs/devices/galaxy-a30s.md) · [Contributing](CONTRIBUTING.md)

- **Typed handles.** A process can use only what it was handed: no global names, no file descriptors. Passing a handle on can narrow its rights, never widen them.
- **Unsafe code in one place.** Only `framework/` may contain `unsafe`. Drivers and kernel services are safe Rust, and CI checks it.
- **A board is a folder.** A devicetree and one `device.toml` describe the hardware. Drivers bind to what they find there.

## Status

Early, and not ready for daily use. Interfaces still change.

These parts work and are tested in QEMU on AArch64 and RISC-V with every change:

- all cores start, and a preemptive scheduler shares them
- programs run in user mode, separated from the kernel and from each other
- they talk through channels, handles and asynchronous rings
- a small text console runs as a user program, started from an initramfs
- the kernel hands devices memory for DMA and runs its own work in asynchronous tasks
- in QEMU, the kernel and programs read and write the partitions of virtio disks, and the
  kernel reads EROFS images, also compressed ones

The kernel's tests also pass on a real phone, the Samsung Galaxy A30s, on all eight cores.

Missing so far: storage on real devices, a writable file system, networking, USB, graphics beyond a text screen, power management and running Linux programs.

## Try it

You need [rustup](https://rustup.rs), `dtc` and QEMU. Rustup fetches the right Rust version by itself. The Rust package of a Linux distribution is not enough, it cannot build for bare hardware.

```sh
git clone https://github.com/spellx-project/spellx
cd spellx
scripts/run-qemu-aarch64.sh
```

The script builds the kernel, boots it with four cores and prints what it says. For RISC-V, use `scripts/run-qemu-riscv64.sh`. To run the tests inside the kernel:

```sh
scripts/run-qemu-selftest.sh aarch64
```

The tests also measure timing, so they can fail while the computer is busy. Then run them again with `SELFTEST_LIGHT_LOAD=1` in front, as CI does.

## Layout

| Folder | What is in it |
|---|---|
| `framework/` | boot, memory, interrupts, timers: everything that touches hardware |
| `kernel/` | handles, channels, processes, scheduling |
| `class/`, `drivers/`, `bus/` | what each kind of driver must do, the drivers, and the buses they sit on |
| `storage/` | partitions, the EROFS file system and LZ4 |
| `devices/`, `chips/` | boards and the chips they share |
| `tools/`, `scripts/` | board and driver descriptions, boot images, QEMU runs, checks |
| `docs/` | design, drivers, devices, RFCs |

## Contributing

Questions and design feedback are welcome as issues. Please open one before starting a large change. [CONTRIBUTING.md](CONTRIBUTING.md) has the rules and checks, [SECURITY.md](SECURITY.md) says how to report a security problem.

## Licence

The kernel, framework and drivers are [GPL-2.0-only](LICENSE). `idl/` is MIT OR Apache-2.0.

The SpellX name and logo, including the banners in `docs/assets/`, are not under an open licence.
