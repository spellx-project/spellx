<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Exynos 7904

Shared hardware notes for Samsung Galaxy A30s boards with the Exynos 7904 SoC.
The Exynos 7904 is a variant of the Exynos 7885. Mainline Linux describes the
SoC in the `samsung,exynos7885` device tree and the A30s stock kernel identifies
the platform as `universal7904` with `TARGET_BOOTLOADER_BOARD_NAME := exynos7904`.

## Source documents

The values below and in `devices/galaxy-a30s/` are taken from these local
sources. Paths are relative to the local porting workspace, which is not part
of this repository:

- Working Linux Galaxy A30s board tree:
  `linux/arch/arm64/boot/dts/exynos/exynos7885-a30s.dts`.
- Working Linux Exynos 7885 SoC tree:
  `linux/arch/arm64/boot/dts/exynos/exynos7885.dtsi`.
- Stock live devicetree dump:
  `ft/dtb.img.fdt0.dtb.dts`
  and `ft/live-dt/`.
- Working Exynos 7885 Galaxy A40 reference tree:
  `a40-gentoo-ref/mainline/kernel/exynos7885-a40.dts`.
  The A30s working devicetree has no ramoops node; the ramoops values and node
  shape come from this A40 reference.
- Current Galaxy A30s BOOT partition backup (working Linux/uniLoader image, not
  stock Android):
  `../reports/a30s-boot-backup.img`,
  SHA-256 `39a8fe74f2c29165d6d137b7c6f39e3e4105fb98a97debaa932e9bf9e6f0ee1a`.
  Its kernel payload is byte-for-byte the compiled uniLoader binary and
  uniLoader `a30s_defconfig` sets `POSITION_INDEPENDENT=y` with
  `TEXT_BASE = 0x87000000`, `PAYLOAD_ENTRY = 0x90000000` and
  `RAMDISK_ENTRY = 0x89000000`; uniLoader copies its embedded Image to
  `0x90000000` and jumps there.
- Linux watchdog binding,
  `Documentation/devicetree/bindings/watchdog/samsung-wdt.yaml`,
  <https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/plain/Documentation/devicetree/bindings/watchdog/samsung-wdt.yaml>.

## CPU topology

The working Linux SoC tree has two clusters and eight CPUs:

| CPU | Compatible | MPIDR `reg` | Cluster |
|---|---|---|---|
| cpu0 | `arm,cortex-a53` | `0x100` | cluster0 |
| cpu1 | `arm,cortex-a53` | `0x101` | cluster0 |
| cpu2 | `arm,cortex-a53` | `0x102` | cluster0 |
| cpu3 | `arm,cortex-a53` | `0x103` | cluster0 |
| cpu4 | `arm,cortex-a53` | `0x200` | cluster0 |
| cpu5 | `arm,cortex-a53` | `0x201` | cluster0 |
| cpu6 | `arm,cortex-a73` | `0x0` | cluster1 |
| cpu7 | `arm,cortex-a73` | `0x1` | cluster1 |

PSCI uses `arm,psci` with `method = "smc"`, `cpu_suspend = <0xc4000001>`,
`cpu_off = <0x84000002>` and `cpu_on = <0xc4000003>`, as in the working A30s
tree and the stock live DT. The stock Samsung tree numbers the A53 cluster as
cluster1 and the A73 cluster as cluster0; mainline uses the opposite labels.

## GIC-400

The working `exynos7885.dtsi` binds `arm,gic-400` with four register regions:

| Region | Address | Size |
|---|---|---|
| distributor | `0x12301000` | `0x1000` |
| CPU interface | `0x12302000` | `0x2000` |
| virtual interface control | `0x12304000` | `0x2000` |
| virtual CPU interface | `0x12306000` | `0x2000` |

Its maintenance interrupt is PPI 9,
`GIC_CPU_MASK_SIMPLE(8) | IRQ_TYPE_LEVEL_HIGH`, encoded as `<1 9 0xff04>`.
This matches the GICv2 driver binding in `drivers/irq/gic-v2/`. The stock live
DT describes the same distributor address with `arm,cortex-a15-gic`, a
`0x1000` CPU interface window and `<1 9 0xf04>`; the working mainline tree is
authoritative for `devices/galaxy-a30s/devicetree.dts`.

## ARM architected timer

The working `exynos7885.dtsi` timer uses `arm,armv8-timer` with PPIs 13, 14, 11
and 10, active low and CPU mask `GIC_CPU_MASK_SIMPLE(8)`, encoded as
`<1 13 0xff08>` and the corresponding values for the other three. The timer
runs at 26 MHz: the working A30s board sets `oscclk` to `26000000` and the
stock live DT has `clock-frequency = <0x18cba80>`.

## UARTs

Mainline `exynos7885.dtsi` defines three UARTs with
`"samsung,exynos7885-uart", "samsung,exynos5433-uart"`, a 0x100 register
window and level-high SPI interrupts:

| Node | Address | IRQ | FIFO | Stock function |
|---|---|---|---|---|
| `serial_0` | `0x13800000` | SPI 246 | 64 bytes | UART_HEALTH, disabled |
| `serial_1` | `0x13810000` | SPI 247 | 256 bytes | UART_BTWIFIFM, logging UART |
| `serial_2` | `0x13820000` | SPI 279 | 256 bytes | UART_DEBUG, debug console |

All three nodes are disabled in the working `exynos7885.dtsi`, the working A30s
board tree and the stock live DT. The A30s board description therefore has no
required console driver. The stock tree also lists three USI UARTs at
`0x13920000` (SPI 270), `0x13940000` (SPI 274) and `0x13980000` (SPI 278), each
with a 64-byte FIFO; they are not instantiated in the mainline
`exynos7885.dtsi`.

## Watchdog

The stock live DT node at `watchdog@10060000` provides the A30s watchdog facts:

- compatible `"samsung,exynos8-wdt"`
- reg `0x10060000` size `0x100`
- interrupt `<0 0xe9 0>` (SPI 233, level high)
- `timeout-sec = <30>`
- `samsung,syscon-phandle` pointing to the PMU syscon at `system-controller@11c80000`
  (stock live DT compatible `"samsung,exynos7885-pmu", "syscon"`, reg
  `0x11c80000` size `0x10000`; the mainline `exynos7885.dtsi` adds
  `"samsung,exynos7-pmu"` between them, which is what the board devicetree uses)

The stock node also references two clock-controller cells; the mainline tree
has no clock provider wired for this node, so `devices/galaxy-a30s/devicetree.dts`
omits `clocks`. The mainline `samsung-wdt.yaml` binding has no Exynos 7885
specific compatible; the board node uses the stock `samsung,exynos8-wdt` value.

## Pin controller and keys

The pin controller ALIVE block is `pinctrl@11cb0000` with compatible
`samsung,exynos7885-pinctrl`. In the Exynos 7885 bank layout the GPA1 bank
starts at offset `0x60`; with the alive bank register layout (`CON` at `0x00`,
`DAT` at `0x04`, `PUD` at `0x08`, `DRV` at `0x0c`) the GPA1 data register is at
offset `0x64`. The mainline Exynos 7885 GPIO keys devicetree binding places
Volume Up, Volume Down and Power active-low on GPA1 pins 5, 6 and 7. The
SpellX console shell reads this data register without changing the pinmux.

## Memory controller

The working A30s board tree and mainline `exynos7885.dtsi` do not describe a
memory controller or dynamic memory controller node. The stock live DT exposes
downstream `samsung,exynos-devfreq` DVFS domains at `0x17000010` (MIF),
`0x17000020` (INT), `0x17000040` (DISP), `0x17000050` (CAM), `0x17000060`
(AUD) and `0x17000070` (FSYS) with `reg` size zero and no mainline compatible.
Those are vendor driver interface details, not a mainline memory controller
binding, and no memory controller node is instantiated in the board devicetree.

## Memory layout and reserved memory

The working Linux A30s devicetree describes RAM in one `memory@80000000` node
with three ranges, matching the live stock DT:

| Address | Size |
|---|---|
| `0x0_80000000` | `0x3a600000` |
| `0x0_c0000000` | `0x40000000` |
| `0x8_80000000` | `0x80000000` |

The working A30s devicetree reserves:

| Node | Address | Size |
|---|---|---|
| `framebuffer@ec000000` | `0xec000000` | `0x1400000` |
| `modem@f5400000` | `0xf5400000` | `0x7800000` |
| `cp-ram-logging@fcc00000` | `0xfcc00000` | `0x2000000` |
| `gnss@ffc00000` | `0xffc00000` | `0x400000` |
| `tima@b8000000` | `0xb8000000` | `0x200000` |
| `sec-debug-magic@80000000` | `0x80000000` | `0x1000` |
| `seclog@c0000000` | `0xc0000000` | `0x80000` |
| `wifibt@e9000000` | `0xe9000000` | `0x400000` |
| `abox@e9400000` | `0xe9400000` | `0x400000` |

It also defines a reusable `shared-dma-pool` `decon-pool` of size `0x4000000`
with `alloc-ranges = <0x0 0x80000000 0x80000000>`. The stock live DT has older
reservation values for the modem and CP logging regions; the working A30s tree
above is authoritative.

The working A30s devicetree has no ramoops node. We borrowed the region sizes
from the working Galaxy A40 Exynos 7885 reference but deliberately omit
`pmsg-size` so the single early writer layout matches Linux ramoops, with the
address derived from the A30s memory map:

| Field | Value |
|---|---|
| `reg` | `<0x0 0xba400000 0x200000>` |
| `record-size` | `<0x40000>` |
| `console-size` | `<0x100000>` |

The `record-size` dmesg zones fill the region from base through
`size - console-size` (`0xba400000..0xba4fffff`), followed by `console-size`
(`0x100000`) at the end (`0xba500000..0xba5fffff`).

The A40 places its 2 MiB ramoops at the last 2 MiB of its first memory bank
(A40 first bank ends at `0xbda00000`, ramoops at `0xbd800000`). The A30s first
bank ends at `0xba600000`, so the same rule gives `0xba400000` with size
`0x200000`, covering `0xba400000..0xba5fffff`. Phone evidence from
`adb shell 'cat /proc/iomem'` reports A30s System RAM as
`80000000-ba5fffff`, `c0000000-ffffffff` and `880000000-8fffffff`;
`0xba400000..0xba5fffff` is inside `80000000-ba5fffff`. The A40 address
`0xbd800000` lies in the hole `0xba600000..0xbfffffff` and is not System RAM
on the A30s.

The same address, size, record and console values are recorded in
`devices/galaxy-a30s/device.toml` and the node is added to
`devices/galaxy-a30s/devicetree.dts` inside `reserved-memory`.

## Chosen display

The working A30s devicetree uses the framebuffer left by S-Boot in the stock
`fb_handover` region: `simple-framebuffer` at `0xec000000`, width 720, height
1560, stride 2880, format `a8r8g8b8`, with `display0` as alias and
`stdout-path = "display0"`. The board chosen node sets
`spellx,boot-source = "firmware"`.

## Boot image

The current BOOT partition backup
`../reports/a30s-boot-backup.img` is
the working Linux/uniLoader droidloom boot image, not stock Android. Its kernel
starts with uniLoader rather than an arm64 Linux Image header, so `bootimg
check` passes without `--require-kernel-header`. Parsing it as an Android boot
version 0 image gives these exact header fields:

| Field | Value |
|---|---|
| `header_version` | `0` |
| `page_size` | `2048` |
| `base` | `0x10000000` |
| `kernel_offset` | `0x8000` |
| `kernel_addr` | `0x10008000` |
| `ramdisk_offset` | `0x1000000` |
| `ramdisk_addr` | `0x11000000` |
| `second_offset` | `0` |
| `tags_offset` | `0x100` |
| `tags_addr` | `0x10000100` |
| `board` | empty |
| `cmdline` | empty |
| `os_version` | `0x1a00017b` |
| `dtb` / `recovery_dtbo` | absent in header version 0 |

`devices/galaxy-a30s/device.toml` records these values and carries the kernel
load address `0x10008000`. That value is the boot-image header field and the
linker physical base; it does not by itself prove where S-Boot places the
kernel payload. The working and stock devicetrees, the backup header and
payload, and the uniLoader build configuration and compiled binary are the
sources for this placement evidence. SpellX derives its runtime physical image
base in early AArch64 boot from the PC-relative address of `boot_image_start`
and maps the linked high virtual image to that runtime base. The `a30s-probe`
kernel feature reports the runtime physical base, entry EL and boot DTB pointer.
Only the BOOT partition is flashed.
