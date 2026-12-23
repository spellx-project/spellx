<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Framebuffer text console

`framework/src/framebuffer.rs` provides a minimal text console over a
firmware-provided `simple-framebuffer` node.

## Parsing

`FramebufferInfo::from_dtb(dtb)` parses the devicetree and
`FramebufferInfo::from_fdt(&fdt)` selects the framebuffer node:

1. If `/chosen` has `stdout-path`, the path or `/aliases` entry is resolved.
   When it points at a node whose compatible list contains
   `simple-framebuffer`, that node is used.
2. Otherwise the first `simple-framebuffer` node below `/chosen` is used.

The parser reads `reg`, `width`, `height`, `stride` and `format` and requires
`format = "a8r8g8b8"`. Validation rejects zero width or height, a stride
smaller than `width * 4`, a stride or base address not divisible by 4, a
region whose base plus length overflows, and a region shorter than
`stride * height`.

Galaxy A30s working Linux devicetree facts used by the parser:

| Property | Value |
|---|---|
| Node | `/chosen/framebuffer@ec000000` |
| Compatible | `simple-framebuffer` |
| `reg` | `<0x0 0xec000000 0x448e00>` |
| `width` | `720` |
| `height` | `1560` |
| `stride` | `2880` |
| `format` | `a8r8g8b8` |
| `stdout-path` | `display0`, aliased to `/chosen/framebuffer@ec000000` |

## Rendering

`TextConsole::open(info)` maps the framebuffer through `MmioRegion::memory`,
which uses the physical address before MMU setup and the direct map after
`framework::mm::kernel::init`. Pixels are 32-bit `a8r8g8b8` values in the layout
from the Linux simple-framebuffer binding: alpha in bits 31:24, red in 23:16,
green in 15:8 and blue in 7:0. The default colors are opaque white foreground
`0xffffffff` on opaque black background `0xff000000`.

The console uses an embedded 8x8 bitmap font covering printable ASCII
`0x20..=0x7e`; `GLYPH_WIDTH` and `GLYPH_HEIGHT` are both 8. It handles `\n`,
`\r`, `\t` and backspace, wraps at the right edge, scrolls the framebuffer up
by one glyph row when the cursor reaches the bottom, and clips writes against
the validated width, height and region bounds. Writes return `Result<(),
FramebufferError>`; MMIO failures propagate as `FramebufferError::Mmio`.

## Kernel console wiring

`TextConsole` implements `core::fmt::Write` and exposes
`write_bytes(&mut self, bytes: &[u8]) -> Result<(), FramebufferError>`. The
kernel installs it before board probe using the selected firmware devicetree,
falling back to the embedded board devicetree when the firmware handover does
not contain a `simple-framebuffer` node. If the framebuffer clears, the kernel
stores the console in the framebuffer spin lock and registers a writer that
forwards console output to it. A discovered serial driver replaces that writer
with the serial console. Framework console writes are serialized and also
appended to the ramoops console zone.

## Userspace shell

The `console-shell` kernel feature runs a small userspace program after normal
kernel initialisation. The `galaxy-a30s` feature enables it, so the normal A30s
BOOT image starts the shell; the QEMU console script enables it explicitly.
The kernel creates two channels for the shell process: handle 0 is the log
channel with write rights, and handle 1 is the key channel with read rights.
The shell writes its menu, selection changes and command results to the log
channel. The kernel copies every log line to the framework console, which
reaches the framebuffer on the A30s and the serial console on QEMU virt.

The built-in commands are `help`, `keys`, `status` and `about`. Volume Up and
Volume Down move the selection through the command list with wrap-around, and
Power runs the selected command. The shell blocks on its key channel between
events, so it consumes no processor time while idle.

The kernel supervisor polls keys every 10 ms, injects one-byte messages into
the key channel and wakes the blocked reader. On the A30s the key source is the
Exynos 7885 pin controller ALIVE block at `0x11cb0000`: the GPA1 data register
is at offset `0x64` and pins 5, 6 and 7 are active-low Volume Up, Volume Down
and Power. The kernel reads GPA1 DAT without changing the pinmux, debounces
pressed transitions with two stable polls and reports each press once. The
pinctrl register layout comes from the mainline Exynos 7885 pinctrl driver and
the active-low GPA1 key pins follow the Exynos 7885 GPIO keys devicetree
binding used by the Galaxy A20e and Galaxy A8 2018; the Galaxy A30s live
devicetree provides the pinctrl ALIVE node. The A30s board devicetree carries
the same pinctrl node as the embedded fallback. The key path has not been
validated on physical A30s hardware.

On QEMU the supervisor injects a fixed key sequence (`p d p d p u p d p`) into
the same key channel, closes the channel and expects the shell to process every
event and exit cleanly. `scripts/run-qemu-console.sh <aarch64|riscv64>` checks
the resulting `shell: ready`, `shell: run=...`, command output,
`shell: input closed` and `console: shell pass=true` lines. QEMU virt has no
`simple-framebuffer` node, so the QEMU test checks the userspace-to-console
path through the serial writer while the framebuffer pixel path is covered by
the host framebuffer tests.

On the A30s the shell runs until the board `auto_reboot_seconds` delay expires
(10 seconds), then the kernel closes the key channel, waits for the shell to
exit, prints `console: shell pass=true` or `console: shell pass=false`, writes
the marker and early log to the TWRP pmsg ramoops record, sets the Samsung
recovery reset reason and resets through PMU `SWRESET` with a PSCI fallback.
The S3C2410 watchdog is armed for 30 seconds before the shell starts, so a
hang still resets into recovery.

## Source documents

- Linux kernel `drivers/video/fbdev/simplefb.c`: `simplefb_parse_dt` and the
  `simple-framebuffer` compatible.
- Linux kernel
  `Documentation/devicetree/bindings/display/simple-framebuffer.yaml`:
  `simple-framebuffer` node placement under `/chosen`, `width`, `height`,
  `stride`, `format` and `stdout-path` alias rules.
- Linux kernel `include/linux/platform_data/simplefb.h`: `a8r8g8b8` bit
  offsets `{16, 8}` red, `{8, 8}` green, `{0, 8}` blue and `{24, 8}` alpha.
- Galaxy A30s working Linux devicetree
  `linux/arch/arm64/boot/dts/exynos/exynos7885-a30s.dts`: `/aliases`
  `display0`, `/chosen` `stdout-path` and `framebuffer@ec000000` properties.
