<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Adding a board

A board is a folder in `devices/` with a devicetree and one `device.toml`. If its
interrupt controller and serial port already have drivers, it needs no other code than a
few lines in the build.

## 1. Collect the facts

| Fact | Where to look |
|---|---|
| start and size of memory | devicetree, `/proc/iomem` of a running Linux |
| CPUs and how to start them | `cpus` and `psci` in the devicetree |
| interrupt controller, serial port | devicetree |
| address where the bootloader puts the kernel | header of a boot image that works |
| memory that survives a reset | `ramoops` in the devicetree of a similar board |

Write down where each value comes from, as a comment next to it. A wrong address can hang
the board without a message.

## 2. Describe the board

`devices/<name>/devicetree.dts` describes the hardware. The kernel uses the tree of the
firmware when there is one and falls back to this one. Set
`spellx,boot-source = "embedded"` in `/chosen` if the tree of the firmware is not usable.

`devices/<name>/device.toml`:

```toml
# SPDX-License-Identifier: GPL-2.0-only

name = "example-board"
architecture = "aarch64"
devicetree = "devicetree.dts"
kernel_load_address = 0x40080000
disabled_drivers = []

[overrides]

[required]
console = "/soc/serial@9000000"
```

| Key | Meaning |
|---|---|
| `architecture` | `aarch64` or `riscv64` |
| `chip` | folder in `chips/`, optional |
| `kernel_load_address` | needed for AArch64, page aligned |
| `disabled_drivers` | drivers that must not bind on this board |
| `[overrides]` | another driver for a `compatible` string |
| `[required]` | devices without which the kernel stops, as role and path |
| `[ramoops]` | memory for panic records, if the devicetree has none |
| `[boot_image]` | the header of an Android boot image, see `devices/galaxy-a30s/` |

## 3. Add it to the build

1. `kernel/Cargo.toml`: a feature with the name of the board that lists its drivers.
2. `kernel/build.rs`: the board in `select_board`.
3. `.github/workflows/ci.yml`: the board next to the others, so that it is built and
   checked with every change.

```sh
cargo build -p spellx-kernel --target aarch64-unknown-none --features example-board
```

The build reads the devicetree, matches the drivers and reports what does not fit: a
missing feature, a required device without a driver, or a cycle of dependencies.

## 4. Start it

Start with something that cannot damage the board, such as loading the kernel into memory
from the bootloader. The first lines of a boot that works look like this:

```
SpellX
psci: conduit=Hvc
boot: mode=EL1
memory: total=65536 free=62487 reserved=2905
```

Without a serial port, use the framebuffer console or read the panic records after a
reset. [Galaxy A30s](devices/galaxy-a30s.md) shows both, and how to get back to the
previous system.

Then run the [selftest](testing.md#the-selftest) on the board. It covers what QEMU cannot show: real caches, real
timing and the real interrupt controller.

Describe the board in `docs/devices/<name>.md`: how to build, install and restore, and what
does not work yet. Facts about the chip that other boards could use go to `chips/<name>/README.md`.
