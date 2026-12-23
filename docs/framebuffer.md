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
`write_bytes(&mut self, bytes: &[u8]) -> Result<(), FramebufferError>`. Kernel
bring-up can install it as the global console with the same pattern as the
serial console:

```rust
let info = framework::framebuffer::FramebufferInfo::from_dtb(context.devicetree())?;
let console = framework::framebuffer::TextConsole::open(info)?;
// Store `console` in a static spin lock and register a fn(&[u8]) that locks
// it and calls `write_bytes`. `fmt::Write::write_str` forwards to the same
// path for formatted output.
```

The framework module is not wired into `kernel/src/main.rs` or
`kernel/build.rs`; bring-up owns that integration.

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
