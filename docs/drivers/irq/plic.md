<!-- SPDX-License-Identifier: GPL-2.0-only -->

# PLIC interrupt controller driver

Driver crate: `drivers/irq/plic` (`plic`, package name `plic`).
Class: `irq`.

## Binding

Compatible strings: `riscv,plic0`, `sifive,plic-1.0.0`.

Resources: `mmio` (complete PLIC register region; the required length depends
on the boot hart's context, see below).

## Registers used

| Register | Offset | Access | Use |
|---|---|---|---|
| Source priority | `0x0 + 4 * source` | 32-bit read/write | Read priority on enable, set default 1 if zero, write priority |
| Context enable bits | `0x2000 + context * 0x80 + (source / 32) * 4` | 32-bit read-modify-write | Enable or disable a source for the selected context |
| Context threshold | `0x200000 + context * 0x1000` | 32-bit write | Set to 0 during probe to accept all priorities |
| Context claim/complete | `0x200000 + context * 0x1000 + 4` | 32-bit read/write | Claim a pending source and write back to complete it |

The controller uses the boot hart's supervisor context instead of a fixed
context number. The framework boot hart's hardware id comes from
`framework::cpu::hardware_id(framework::cpu::boot())` (or 0 when the id is
unknown); with the standard two contexts per hart layout (context `2 * hart`
is M-mode and `2 * hart + 1` is S-mode), the selected context is
`hardware_id * 2 + 1`. For hart 0 this is context 1 at `0x201000`; for example
hart 2 uses context 5 at `0x205000` and enable bank 5 at `0x2280`. Every
context uses its own enable bank at `0x2000 + context * 0x80` and its own
threshold/claim pair at `0x200000 + context * 0x1000`, so the driver spans all
contexts rather than hard-coding context 1.

## Behavior

`Plic::probe` requires `mmio` and returns `DriverError::MissingMmio` when it
is absent. It computes the boot hart's S-mode context, checks that the
threshold and claim registers for that context fit in the region (claim offset
`0x200000 + context * 0x1000 + 4`, so at least that offset plus 4 bytes are
required), returning `DriverError::Mmio(MmioError::OutOfBounds)` when the
region is too short, then clears that context's threshold.

`Plic` implements `irq::IrqController`:

- `map_interrupt` expects exactly one cell containing a source number from 1
  to 1023. Other cell counts or out-of-range sources return
  `IrqError::InvalidSpecifier`.
- `enable` validates the source range (1 to 1023), programs priority 1 when
  the source priority is currently zero, and sets the selected context's
  enable bit with a read-modify-write.
- `disable` clears only the selected context's enable bit with a
  read-modify-write.
- `set_priority` validates the source range and writes the priority as a
  32-bit value at `4 * source`.
- `claim` reads the selected context's claim register: zero means no pending source,
  values above 1023 return `IrqError::InvalidNumber`, and valid sources are
  returned as `Ok(Some(source))`.
- `eoi` validates the source range and writes the source number back to the
  claim/complete register. The PLIC ignores this write for a disabled source, and
  the kernel disables a source before it completes the claim, so the source is
  enabled for the time of the write.

MMIO failures are mapped to `IrqError::Device`.

## Source documents

- RISC-V Platform-Level Interrupt Controller Specification: memory map and
  interrupt claim process.
- SiFive FU540-C000 Manual, Platform-Level Interrupt Controller chapter:
  PLIC register map and context configuration.

## Host tests

`drivers/irq/plic/tests/plic.rs` covers missing and undersized resources,
boot-hart context selection and threshold initialization, source mapping and
rejection, enable priority and enable-bit programming, disable bit clearing,
priority writes, claim decoding, and completion writes against
`framework::testing::fake_mmio`.
