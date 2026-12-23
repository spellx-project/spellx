<!-- SPDX-License-Identifier: GPL-2.0-only -->

# GICv2 interrupt controller driver

Driver crate: `drivers/irq/gic-v2` (`gic-v2`, package name `gic-v2`).
Class: `irq`.

## Binding

Compatible strings: `arm,cortex-a15-gic`, `arm,gic-400`.

Resources: `mmio` (distributor frame, GICD), `mmio2` (CPU interface frame,
GICC). `irq` is not used by this controller driver.

## Registers used

| Register | Offset | Access | Use |
|---|---|---|---|
| `GICD_CTLR` | `0x000` | 32-bit write | Write only the forwarding enable bit 0 during probe |
| `GICD_ISENABLER` | `0x100 + (intid / 32) * 4` | 32-bit read-modify-write | Set the interrupt enable bit |
| `GICD_ICENABLER` | `0x180 + (intid / 32) * 4` | 32-bit write | Write the interrupt bit to clear it |
| `GICD_IPRIORITYR` | `0x400 + intid` | 8-bit write | Set the interrupt priority byte |
| `GICD_ITARGETSR` | `0x800 + intid` | 8-bit write | Route SPI to CPU interface 0 on enable |
| `GICD_SGIR` | `0xf00` | 32-bit write | Send a software-generated interrupt to the target CPU list |
| `GICC_CTLR` | `0x000` | 32-bit write | Enable the CPU interface |
| `GICC_PMR` | `0x004` | 32-bit write | Set priority mask to `0xff` |
| `GICC_IAR` | `0x00c` | 32-bit read | Claim the highest-priority interrupt |
| `GICC_EOIR` | `0x010` | 32-bit write | Signal end of interrupt |

Register base constants are validated at probe time through framework
`Register32` and `Register8` values. Dynamic bank, priority and target offsets
are calculated with checked arithmetic.

## Behavior

`GicV2::probe` requires both `mmio` and `mmio2`. It returns
`DriverError::MissingMmio` or `DriverError::MissingMmio2` when either is
absent, and `DriverError::Mmio(MmioError::OutOfBounds)` when the distributor is
shorter than `0x801` bytes or the CPU interface is shorter than `0x14` bytes.
It then writes only the forwarding enable bit 0 to `GICD_CTLR`, sets `GICC_PMR`
to `0xff` and enables `GICC_CTLR`. `GICD_IGROUPR` is never programmed: group
assignment is firmware policy, and Linux `drivers/irqchip/irq-gic.c` likewise
only writes `GICD_ENABLE` in `gic_dist_init()`. In the secure GIC view bit 0 is
`EnableGrp0`; in the non-secure view the banked `GICD_CTLR` aliases bit 0 to
`EnableGrp1`, so the same single write enables forwarding in either view. The
write is not a read-modify-write, so unrelated bits visible only in the current
security view are not preserved or modified.

`GicV2` implements `irq::IrqController`:

- `map_interrupt` accepts three-cell `<type number flags>` specifiers. Type 0
  is an SPI with INTID `32 + number`; type 1 is a PPI with INTID `16 + number`.
  INTIDs above 1019, PPI numbers of 16 or more, other types and wrong-length
  specifiers return `IrqError::InvalidSpecifier`.
- `enable` sets the bank bit in `GICD_ISENABLER` for any INTID below 1020,
  including SGIs and PPIs in bank 0, and routes SPIs to CPU interface 0 through
  `GICD_ITARGETSR`.
- `disable` writes the target bit to `GICD_ICENABLER`; the register is
  write-one-to-clear, so no read-modify-write is performed.
- `set_priority` writes the priority byte at `GICD_IPRIORITYR + intid`.
- `claim` reads `GICC_IAR`, masks the interrupt ID and returns `Ok(None)` for
  IDs 1020 and above.
- `eoi` writes the interrupt ID to `GICC_EOIR`. Numbers above 1019 return
  `IrqError::InvalidNumber`.
- `init_cpu` initialises the calling CPU's interface by writing `GICC_PMR` to
  `0xff` and enabling `GICC_CTLR`, so each secondary CPU can bring up its own
  interface. It is a no-op in the default controller trait.
- `send_ipi` validates a target CPU below 8 and interrupt number below 16 and
  writes `GICD_SGIR` with the SGI number and target list `0xff` (all CPUs).
  The devicetree does not describe how target-list bits map to CPU
  interfaces, so broadcasting guarantees the target receives the IPI.

MMIO errors from controller accesses are reported as `IrqError::Device`.

## Source documents

- ARM Generic Interrupt Controller Architecture Specification, version 2.0:
  distributor and CPU interface register descriptions.
- ARM CoreLink GIC-400 Generic Interrupt Controller Technical Reference
  Manual: GICD and GICC frame register map.
- Linux kernel `drivers/irqchip/irq-gic.c`: `gic_dist_init()` and
  `gic_cpu_if_up()` enable forwarding through `GICD_CTLR` without touching
  `GICD_IGROUPR`.

## Host tests

`drivers/irq/gic-v2/tests/gic_v2.rs` exercises probe resource and size
validation, probe initialization writes for secure and non-secure GIC views
(including that `GICD_IGROUPR` is untouched), SPI and PPI mapping, enable bank
bits and SPI target routing, disable clear writes, priority writes, claim with
spurious IDs, and EOI writes against `framework::testing::fake_mmio` regions.
