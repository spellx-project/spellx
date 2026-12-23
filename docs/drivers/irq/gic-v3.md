<!-- SPDX-License-Identifier: GPL-2.0-only -->

# GICv3 interrupt controller driver

Driver crate: `drivers/irq/gic-v3` (`gic-v3`, package name `gic-v3`).
Class: `irq`.

## Binding

Compatible string: `arm,gic-v3`.

Resources: `mmio` (distributor frame, GICD), `mmio2` (redistributor frame,
GICR, at least `0x20000` bytes for the RD base and SGI base frames; per-CPU
frames are accessed at `current_id * 0x20000`).

## Registers used

| Register | Offset | Access | Use |
|---|---|---|---|
| `GICD_CTLR` | `0x0000` | 32-bit read-modify-write | Set `ARE_NS` (bit 4), `EnableGrp1` (bit 0) and `EnableGrp1A` (bit 1), poll `RWP` (bit 31) |
| `GICD_IGROUPR` | `0x0080 + (intid / 32) * 4` | 32-bit read-modify-write | Move an SPI to group 1 before enabling it |
| `GICD_ISENABLER` | `0x0100 + (intid / 32) * 4` | 32-bit read-modify-write | Enable an SPI |
| `GICD_ICENABLER` | `0x0180 + (intid / 32) * 4` | 32-bit write | Clear an SPI enable bit |
| `GICD_IPRIORITYR` | `0x0400 + intid` | 8-bit write | SPI priority byte |
| `GICD_IROUTER` | `0x6000 + intid * 8` | two 32-bit writes | Route an SPI to affinity 0, CPU interface 0 |
| `GICR_WAKER` | `0x0014` | 32-bit read-modify-write | Clear `ProcessorSleep` (bit 1), poll `ChildrenAsleep` (bit 2) |
| `GICR_IGROUPR0` | `rd_base + 0x10080` | 32-bit read-modify-write | Move an SGI or PPI to group 1 before enabling it |
| `GICR_ISENABLER0` | `rd_base + 0x10100` | 32-bit read-modify-write | Enable an SGI or PPI on the current CPU |
| `GICR_ICENABLER0` | `rd_base + 0x10180` | 32-bit write | Clear an SGI or PPI enable bit |
| `GICR_IPRIORITYR0` | `rd_base + 0x10400 + intid` | 8-bit write | SGI or PPI priority byte |

`rd_base` is `framework::cpu::current_id() * 0x20000`, so SGI and PPI
configuration on each CPU targets that CPU's own redistributor. The same
stride is used by `init_cpu`, which clears that CPU's `ProcessorSleep` bit in
`GICR_WAKER`, waits for `ChildrenAsleep` to clear and enables the CPU
interface.

The CPU interface is accessed through safe framework wrappers in
`framework::gicv3`, which set `ICC_SRE_EL1.SRE`, `ICC_PMR_EL1 = 0xff` and
`ICC_IGRPEN1_EL1 = 1`, read `ICC_IAR1_EL1` for `claim` and write
`ICC_EOIR1_EL1` for `eoi`. On host test builds those wrappers provide a stub
CPU interface and a deterministic claim queue.

## Behavior

`GicV3::probe` requires both `mmio` and `mmio2`, returning
`DriverError::MissingMmio` or `DriverError::MissingMmio2` when absent, and
`DriverError::Mmio(MmioError::OutOfBounds)` when the distributor is shorter
than `0x10000` bytes or the redistributor is shorter than `0x20000` bytes.
It enables affinity routing and group 1 forwarding in `GICD_CTLR`, waits for
`RWP` to clear with a bounded loop, wakes the redistributor through
`GICR_WAKER` and waits for `ChildrenAsleep` to clear, then enables the CPU
interface. A polling timeout or CPU interface failure returns
`DriverError::Device`.

`GicV3` implements `irq::IrqController` with the same GIC interrupt cell rules
as the GICv2 driver: type 0 SPI maps to INTID `32 + number`, type 1 PPI maps
to INTID `16 + number`, and invalid types, ranges or cell counts return
`IrqError::InvalidSpecifier`. INTIDs are validated to be at most 1019.

- SPI `enable` sets the group 1 bit in `GICD_IGROUPR`, sets the distributor
  enable bit and writes both halves of the routing register to route to
  affinity 0. SGI and PPI `enable` sets the group 1 bit in `GICR_IGROUPR0` and
  the enable bit in the CPU 0 redistributor `GICR_ISENABLER0`.
- `disable` writes only the target bit to `GICD_ICENABLER` or
  `GICR_ICENABLER0`, which are write-one-to-clear.
- `set_priority` writes the priority byte to the distributor for SPIs or to
  the current CPU's redistributor SGI frame for SGIs and PPIs.
- `claim` returns the CPU interface claim result, mapping IDs 1020 and above
  to `Ok(None)`. `eoi` validates the INTID and writes the end-of-interrupt
  register.
- `init_cpu` wakes and enables the current CPU's redistributor and CPU
  interface.
- `send_ipi` sends a GIC SGI to the target CPU's `hardware_id` affinity with
  the requested SGI number below 16, using the framework's GICv3 system
  register helper.

MMIO and CPU interface failures are reported as `IrqError::Device`.

## Source documents

- ARM Generic Interrupt Controller Architecture Specification, version 3 and
  4: GICD, GICR and ICC system register descriptions.

## Host tests

`drivers/irq/gic-v3/tests/gic_v3.rs` checks probe resource and size validation,
distributor and redistributor initialization, the bounded `RWP` timeout, GIC
specifier mapping, group bits, SPI enable and routing writes, PPI enable
writes, disable writes, priority writes, and claim/eoi through
`framework::gicv3::testing`.
