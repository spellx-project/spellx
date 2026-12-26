<!-- SPDX-License-Identifier: GPL-2.0-only -->

# GICv2

The interrupt controller of older AArch64 boards. The code is in `drivers/irq/gic-v2/`.

| | |
|---|---|
| `compatible` | `arm,gic-400`, `arm,cortex-a15-gic` |
| Resources | `mmio` for the distributor, `mmio2` for the CPU interface |
| Used by | Galaxy A30s, QEMU with `gic-version=2` |

## Registers

| Register | Offset | Use |
|---|---|---|
| `GICD_CTLR` | `0x000` | bit 0 forwards interrupts |
| `GICD_ISENABLER`, `GICD_ICENABLER` | `0x100`, `0x180` | enable and disable, one bit each |
| `GICD_IPRIORITYR` | `0x400` | priority, one byte each |
| `GICD_ITARGETSR` | `0x800` | the CPUs that get an interrupt, one byte each |
| `GICD_SGIR` | `0xf00` | send an interrupt to other CPUs |
| `GICC_CTLR`, `GICC_PMR` | `0x000`, `0x004` | turn on the interface of a CPU for all priorities |
| `GICC_IAR`, `GICC_EOIR` | `0x00c`, `0x010` | claim and complete |

## Behaviour worth knowing

- **Groups.** The driver never writes `GICD_IGROUPR`, because the firmware decides which interrupts
  belong to the secure world. It writes only bit 0 of `GICD_CTLR`, which has the right meaning in both
  worlds.
- **Devices.** Their interrupts go to the CPU that has probed the controller.
- **Bits of CPUs.** The chip decides which bit of `GICD_ITARGETSR` and `GICD_SGIR` belongs to which CPU,
  and the devicetree does not say it. Each CPU reads its own bit when it starts. An interrupt for a CPU
  that has not done so yet goes to all.
- **Interrupts between CPUs.** `GICC_IAR` also says which CPU has sent the interrupt, and the completion
  has to repeat this. The driver remembers what each CPU has read.
- **Numbers.** In the devicetree, an interrupt is a type, a number and flags. A shared one (0) gets the
  number plus 32, and a private one (1) the number plus 16. The flags are ignored.

## Not supported

Choosing between level and edge, where the setting of the firmware stays. Sending the interrupts of devices
to other CPUs. Virtual machines.

## Sources

- ARM Generic Interrupt Controller Architecture Specification, version 2.0: distributor, CPU interface.
- ARM CoreLink GIC-400 Technical Reference Manual: register map.
