<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Bus layer

This directory is reserved for bus cores such as `usb-core` and `pci-core`. Each bus core will be its own crate here, separate from the controller drivers and the device drivers attached to the bus. Controller drivers and device drivers on a bus are also separate crates with explicit dependencies between them.

Bus drivers get DMA memory through the types in `framework/src/dma.rs`, so they never handle raw addresses or mappings.

This directory currently contains no bus code. The bus layer is documented here and in `docs/ARCHITECTURE.md`, and USB and PCIe devices will enumerate at runtime once the bus cores exist.
