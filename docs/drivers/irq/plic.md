<!-- SPDX-License-Identifier: GPL-2.0-only -->

# PLIC

The interrupt controller of RISC-V boards. The code is in `drivers/irq/plic/`.

| | |
|---|---|
| `compatible` | `riscv,plic0`, `sifive,plic-1.0.0` |
| Resources | `mmio` |
| Used by | QEMU |

## Registers

| Register | Offset | Use |
|---|---|---|
| priority | `0x0 + 4 * source` | set to 1 before a source is enabled, if it is 0 |
| enable | `0x2000 + context * 0x80` | one bit for each source |
| threshold | `0x200000 + context * 0x1000` | 0, which lets everything through |
| claim and complete | `0x200004 + context * 0x1000` | read to claim, write to complete |

## Behaviour worth knowing

- A context is a CPU in one of its modes. The driver uses the supervisor mode of the CPU that has booted,
  which is context `2 * hart + 1` on all boards with two modes for each CPU. All interrupts of devices
  arrive there.
- The controller ignores the completion of a source that is disabled. The kernel disables a source
  before it completes it, so the driver enables the source for the time of the write.
- An interrupt in the devicetree is one number from 1 to 1023.

## Not supported

Sending interrupts to another CPU than the first one, and different priorities. Interrupts between CPUs
do not go through the PLIC but through SBI.

## Sources

- RISC-V Platform-Level Interrupt Controller Specification: memory map, claim process.
- SiFive FU540-C000 Manual, chapter on the PLIC: contexts.
