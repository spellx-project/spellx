<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Bus layer

This directory is reserved for bus cores such as `usb-core` and `pci-core`. Each bus core will be its own crate here, separate from the controller drivers and the device drivers attached to the bus. Controller drivers and device drivers on a bus are also separate crates with explicit dependencies between them.

DMA buffers used by bus drivers will be owned through framework types, so drivers do not manage raw DMA addresses or mappings themselves.

This directory currently contains no bus code. The bus layer is documented here and in `docs/ARCHITECTURE.md`, and USB and PCIe devices will enumerate at runtime once the bus cores exist.
