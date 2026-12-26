<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Buses

A bus finds its devices while the kernel runs and gives each of them to a driver. Every bus is a crate of
its own, and the drivers of its devices are separate crates in `drivers/`.

| Crate | What it does |
|---|---|
| `virtio` | devices of virtual machines: the registers of a slot, and the queue |

`driver.toml` already accepts the IDs of USB and PCI devices, but there is no code for these buses yet.

With the feature `test-support`, `virtio::testing` has a device that a test controls by hand.
