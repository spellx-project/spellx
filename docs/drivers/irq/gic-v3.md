<!-- SPDX-License-Identifier: GPL-2.0-only -->

# GICv3

The interrupt controller of newer AArch64 boards. The code is in `drivers/irq/gic-v3/`.

| | |
|---|---|
| `compatible` | `arm,gic-v3` |
| Resources | `mmio` for the distributor, `mmio2` for the redistributors |
| Used by | QEMU |

## Registers

Each CPU has a redistributor of its own, 128 KiB after that of the CPU before it.

| Register | Offset | Use |
|---|---|---|
| `GICD_CTLR` | `0x0000` | turn on routing and group 1 |
| `GICD_IGROUPR` | `0x0080` | put a shared interrupt into group 1 |
| `GICD_ISENABLER`, `GICD_ICENABLER` | `0x0100`, `0x0180` | enable and disable a shared interrupt |
| `GICD_IPRIORITYR` | `0x0400` | its priority |
| `GICD_IROUTER` | `0x6000` | the CPU that gets it |
| `GICR_WAKER` | `0x0014` | wake up the redistributor |
| `GICR_IGROUPR0`, `GICR_ISENABLER0`, `GICR_ICENABLER0`, `GICR_IPRIORITYR0` | `0x10080`, `0x10100`, `0x10180`, `0x10400` | the same as above for the private interrupts of a CPU |

The rest of the interface consists of system registers, which `framework::gicv3` accesses:
`ICC_IAR1_EL1` claims an interrupt, `ICC_EOIR1_EL1` completes it and `ICC_SGI1R_EL1` sends one to another
CPU.

## Behaviour worth knowing

- Shared interrupts go to the CPU with affinity 0.
- The probe fails if the distributor or the redistributor does not answer after a limited number of
  reads.
- The numbers in the devicetree work as they do for the [GICv2](gic-v2.md).

## Not supported

- Boards where the order of the redistributors is not the order in which the kernel counts its CPUs.
- Choosing between level and edge, where the setting of the firmware stays.
- Interrupts that are messages (ITS), and virtual machines.

## Sources

- ARM Generic Interrupt Controller Architecture Specification, versions 3 and 4: distributor,
  redistributor, system registers.
