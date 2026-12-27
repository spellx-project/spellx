<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/spellx-readme-light.svg">
    <img src="docs/assets/spellx-readme-dark.svg" alt="SpellX — engineered, not assembled." width="100%">
  </picture>
</p>

# SpellX

The kernel of SpellX, an operating system of its own for ARM and RISC-V devices. It is written in Rust and is not a Linux distribution.

[Documentation](docs/README.md) · [Architecture](docs/ARCHITECTURE.md) · [Programs and handles](docs/programs.md) · [Write a program](docs/writing-a-program.md) · [Write a driver](docs/writing-a-driver.md) · [Add a board](docs/adding-a-board.md) · [Contributing](CONTRIBUTING.md)

- **Typed handles.** A process can use only what it was handed: no global names, no file descriptors. Passing a handle on can narrow its rights, never widen them.
- **Unsafe code in one place.** Only `framework/` may contain `unsafe`. Drivers and kernel services are safe Rust, and CI checks it.
- **A board is a folder.** A devicetree and one `device.toml` describe the hardware. Drivers bind to what they find there.

## Status

Early, and not ready for daily use. Interfaces still change.

These parts work and are tested in QEMU on AArch64 and RISC-V with every change:

- All cores start, and a preemptive scheduler divides them among groups of programs.
- Programs are separated from the kernel and from each other. They talk through channels, shared memory and asynchronous rings.
- A program can end others, and limit the memory and the share of the CPUs that they get.
- A menu for the screen and a prompt for commands on the serial port run as ordinary programs.
- The kernel and programs read and write the partitions of virtio disks. Programs open files and directories in EROFS images and start other programs from there.

An earlier version has also run on a real phone, the [Samsung Galaxy A30s](docs/devices/galaxy-a30s.md), on all eight cores. The current one has not been tried there yet.

Missing so far: storage on real devices, a writable file system, networking, USB, graphics beyond a text screen, power management and running Linux programs.

## Try it

You need [rustup](https://rustup.rs), `dtc` and QEMU. Rustup fetches the right Rust version by itself. The Rust package of a Linux distribution is not enough, it cannot build for bare hardware.

```sh
git clone https://github.com/spellx-project/spellx
cd spellx
scripts/run-qemu-console.sh aarch64
```

This builds the kernel and its programs, boots them with four cores, presses a few keys in the menu and prints what happens. For RISC-V, use `riscv64`.

Two more scripts need `cpio`, `sfdisk`, `mkfs.erofs` and `veritysetup` in addition. The first one lets you type commands into the serial port, and Ctrl-A X ends it. The second one runs the tests that the kernel contains:

```sh
scripts/run-qemu-terminal.sh aarch64
SELFTEST_LIGHT_LOAD=1 scripts/run-qemu-selftest.sh aarch64
```

[Testing](docs/testing.md) explains what they check and what to do when one fails.

## Layout

| Folder | What is in it |
|---|---|
| `framework/` | boot, memory, interrupts, timers: everything that touches hardware. The programs are in `framework/userspace/` |
| `kernel/` | handles, channels, processes, scheduling |
| `class/`, `drivers/`, `bus/` | what each kind of driver must do, the drivers, and the buses they sit on |
| `storage/` | partitions, the EROFS file system and LZ4 |
| `devices/`, `chips/` | boards and the chips they share |
| `tools/`, `scripts/` | board and driver descriptions, boot images, QEMU runs, checks |
| `idl/` | the messages between programs and the kernel |
| `docs/` | [guides, reference and design decisions](docs/README.md) |

## Contributing

Questions and design feedback are welcome as issues. Please open one before starting a large change. [CONTRIBUTING.md](CONTRIBUTING.md) has the rules and checks, [SECURITY.md](SECURITY.md) says how to report a security problem.

## Licence

The kernel, framework and drivers are [GPL-2.0-only](LICENSE). `idl/` is MIT OR Apache-2.0.

The SpellX name and logo, including the banners in `docs/assets/`, are not under an open licence.
