<!-- SPDX-License-Identifier: GPL-2.0-only -->

# virtio disk driver

Driver crate: `drivers/block/virtio-blk`. Class crate: `class/block`. Bus crate:
`bus/virtio`, which owns the registers and the queue.

## Binding

`driver.toml` matches device 2 of the bus `virtio`. The devicetree describes slots with
`compatible = "virtio,mmio"`, and the kernel looks into each one when it starts. An empty
slot is not an error.

Resources: `mmio`, `irq` and `dma`, passed on by the bus.

Only version 2 of the register layout is supported. QEMU uses version 1 unless it is
started with `-global virtio-mmio.force-legacy=false`.

## Features

| Feature | Use |
|---|---|
| `VIRTIO_F_VERSION_1` | required |
| `VIRTIO_BLK_F_SIZE_MAX` | limits the size of a request |
| `VIRTIO_BLK_F_RO` | the disk is read-only |
| `VIRTIO_BLK_F_BLK_SIZE` | the block size, 512 bytes without it |
| `VIRTIO_BLK_F_FLUSH` | writes need a flush to be durable, without it they are when they complete |

## Requests

The driver uses one queue of up to 128 descriptors. A request takes three: a header, the
data and a status byte. A device with 128 descriptors therefore works on 42 requests at a
time. A request covers at most 1 MiB in one piece of memory.

Headers and status bytes live in one shared area with a place for each descriptor, so a
request needs no memory of its own there.

## Errors

- A request that the device refuses ends with an error, and the disk stays usable.
- A device that returns something it was never given, or that asks for a reset, is reset
  and not used again. Its open requests end with `BlockError::Gone`, and their buffers are
  never reused, because the device might still write to them.

## Not supported

Discard, several queues, and disks that appear or change their size while the kernel runs.

## Source documents

- Virtual I/O Device (VIRTIO) Version 1.2: 2.7 Split Virtqueues, 4.2 Virtio Over MMIO,
  5.2 Block Device.

## Tests

`bus/virtio/tests/virtio.rs` covers the slot, the negotiation and the queue, with full
queues, answers in any order and answers that make no sense.
`drivers/block/virtio-blk/tests/virtio_blk.rs` covers the requests, a full device, a caller
that stops waiting, and a device that fails. `scripts/run-qemu-selftest.sh` reads and
writes real disk images from all CPUs at once.
