<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Bus layer

A bus core finds devices at runtime and gives each one to its driver. Every bus is a crate of its own, separate from the drivers of the devices on it.

| Crate | State |
|---|---|
| `virtio` | devices of a hypervisor over MMIO: the registers of a slot and the split virtqueue |
| `usb-core`, `pci-core` | do not exist yet; `driver.toml` already accepts their IDs |

Bus drivers get DMA memory through the types in `framework/src/dma.rs`, so they never handle raw addresses or mappings.

With the feature `test-support`, `virtio::testing` provides a device that a driver test controls by hand.
