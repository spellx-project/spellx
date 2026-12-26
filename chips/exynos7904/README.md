<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Exynos 7904

Facts about the chip of the [Galaxy A30s](../../docs/devices/galaxy-a30s.md). The Exynos 7904 is a
variant of the Exynos 7885, and Linux describes both with the name `samsung,exynos7885`.

Sources, with the names that this page uses:

| Name | What it is |
|---|---|
| Linux | `arch/arm64/boot/dts/exynos/exynos7885.dtsi` of mainline Linux |
| A30s port | the devicetree of a mainline Linux that runs on the phone |
| firmware | the devicetree that the firmware of the phone passes to the kernel |
| vendor kernel | the Linux 4.4 that Samsung has published for the phone |

Where they differ, `devices/galaxy-a30s/devicetree.dts` follows the A30s port, because it is known to
work.

## CPUs

| CPUs | Core | Number for PSCI | Capacity |
|---|---|---|---|
| 0 to 3 | Cortex-A53 | `0x100` to `0x103` | 400 |
| 4 and 5 | Cortex-A53 | `0x200`, `0x201` | 400 |
| 6 and 7 | Cortex-A73 | `0x0`, `0x1` | 1000 |

The devicetree groups the six small cores into one cluster and the two large ones into another. It has
no `capacity-dmips-mhz`, so the capacities come from the table of the framework. PSCI is called with
`smc`. All cores are ARMv8.0: no PAN, no atomics in one instruction.

## Interrupts and time

The interrupt controller is a GIC-400.

| Registers | Address | Size |
|---|---|---|
| distributor | `0x12301000` | `0x1000` |
| CPU interface | `0x12302000` | `0x2000` |
| virtual interface control | `0x12304000` | `0x2000` |
| virtual CPU interface | `0x12306000` | `0x2000` |

The timer of ARM runs at 26 MHz and uses the private interrupts 13, 14, 11 and 10. The firmware spells
the node of the controller `interrupt-controller@123001000`, and the kernel keeps this name so that
paths match.

## Memory

| Start | Size |
|---|---|
| `0x80000000` | 934 MiB |
| `0xc0000000` | 1 GiB |
| `0x880000000` | 2 GiB |

These parts belong to somebody else:

| Start | Size | Used by |
|---|---|---|
| `0x80000000` | 4 KiB | the debug area of the firmware |
| `0x92400000` | 32 KiB | the log of the recovery system |
| `0xb8000000` | 2 MiB | the security firmware |
| `0xc0000000` | 512 KiB | its log |
| `0xe9000000` | 4 MiB | Wi-Fi and Bluetooth |
| `0xe9400000` | 4 MiB | audio |
| `0xec000000` | 20 MiB | the picture on the screen |
| `0xf5400000` | 120 MiB | the modem |
| `0xfcc00000` | 32 MiB | the log of the modem |
| `0xffc00000` | 4 MiB | GPS |

The log of the kernel, ramoops, takes the last 2 MiB of the first part, at `0xba400000`. There is no
such area in the A30s port. The sizes come from a port of Linux to the Galaxy A40, which has the same
chip and also uses the end of the first part.

## Screen

The bootloader leaves a picture of 720 by 1560 pixels at `0xec000000`, with 4 bytes per pixel in the
order `a8r8g8b8` and 2880 bytes per line.

## Watchdog

| Property | Value | Source |
|---|---|---|
| registers | `0x10060000`, `0x100` bytes | firmware |
| `compatible` | `samsung,exynos8-wdt` | firmware. Linux has no name for this chip |
| interrupt | shared interrupt 233 | firmware |
| clock | 26 MHz | vendor kernel |
| timeout | 30 seconds | firmware |

## Power management unit

The registers are at `0x11c80000`. The kernel uses four of them to restart the phone. The offsets and
values come from the vendor kernel.

| Offset | Value | Meaning |
|---|---|---|
| `0x400` | 1 | reset the chip |
| `0x808` | `0x12345678` | a reason follows |
| `0x80c` | `0x12345674` | start the recovery system |
| `0x810` | `0xff` | the same for other parts of the firmware |

## Keys

Volume Up, Volume Down and Power are pins 5, 6 and 7 of the bank GPA1. A pressed key reads as 0. The
data register of the bank is at `0x11cb0064`.

## Serial ports

| Address | Interrupt | Used for |
|---|---|---|
| `0x13800000` | shared 246 | sensors |
| `0x13810000` | shared 247 | Bluetooth |
| `0x13820000` | shared 279 | debugging |

All three are disabled in every devicetree, and there is no driver. The board therefore has no console
that it requires.

## Boot image

The header of a boot image for this phone, version 0:

| Field | Value |
|---|---|
| page size | 2048 |
| address of the kernel | `0x10008000` |
| address of the ramdisk | `0x11000000` |
| address of the second stage | 0 |
| address of the tags | `0x10000100` |
| `os_version` | `0x1a00017b` |
| name, command line | empty |

The bootloader ignores the address of the kernel.
