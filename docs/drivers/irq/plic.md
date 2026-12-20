<!-- SPDX-License-Identifier: GPL-2.0-only -->

# PLIC interrupt controller driver

Driver crate: `drivers/irq/plic` (`plic`, package name `plic`).
Class: `irq`.

## Binding

Compatible strings: `riscv,plic0`, `sifive,plic-1.0.0`.

Resources: `mmio` (complete PLIC register region, at least `0x201008` bytes
so context 1 threshold and claim/complete registers are mapped).

## Registers used

| Register | Offset | Access | Use |
|---|---|---|---|
| Source priority | `0x0 + 4 * source` | 32-bit read/write | Read priority on enable, set default 1 if zero, write priority |
| Context 1 enable bits | `0x2080 + (source / 32) * 4` | 32-bit read-modify-write | Enable or disable a source for context 1 |
| Context 1 threshold | `0x201000` | 32-bit write | Set to 0 during probe to accept all priorities |
| Context 1 claim/complete | `0x201004` | 32-bit read/write | Claim a pending source and write back to complete it |

## Behavior

`Plic::probe` requires `mmio` and returns `DriverError::MissingMmio` when it
is absent. It validates the threshold and claim registers, returning
`DriverError::Mmio(MmioError::OutOfBounds)` when the region is shorter than
`0x201008` bytes, then clears the context 1 threshold.

`Plic` implements `irq::IrqController`:

- `map_interrupt` expects exactly one cell containing a source number from 1
  to 1023. Other cell counts or out-of-range sources return
  `IrqError::InvalidSpecifier`.
- `enable` validates the source range (1 to 1023), programs priority 1 when
  the source priority is currently zero, and sets the context 1 enable bit
  with a read-modify-write.
- `disable` clears only the selected context 1 enable bit with a
  read-modify-write.
- `set_priority` validates the source range and writes the priority as a
  32-bit value at `4 * source`.
- `claim` reads the context 1 claim register: zero means no pending source,
  values above 1023 return `IrqError::InvalidNumber`, and valid sources are
  returned as `Ok(Some(source))`.
- `eoi` validates the source range and writes the source number back to the
  claim/complete register.

MMIO failures are mapped to `IrqError::Device`.

## Source documents

- RISC-V Platform-Level Interrupt Controller Specification: memory map and
  interrupt claim process.
- SiFive FU540-C000 Manual, Platform-Level Interrupt Controller chapter:
  PLIC register map and context configuration.

## Host tests

`drivers/irq/plic/tests/plic.rs` covers missing and undersized resources,
threshold initialization, source mapping and rejection, enable priority and
enable-bit programming, disable bit clearing, priority writes, claim
decoding, and completion writes against `framework::testing::fake_mmio`.
