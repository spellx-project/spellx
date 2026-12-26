<!-- SPDX-License-Identifier: GPL-2.0-only -->

# virtio disk

The disk of virtual machines. The code is in `drivers/block/virtio-blk/`, and `bus/virtio/` has the
registers and the queue that all virtio devices share.

| | |
|---|---|
| Bus | `virtio`, device 2. The devicetree only has slots, `virtio,mmio`, and the kernel looks into each of them at boot |
| Resources | `mmio`, `irq`, `dma`, all from the bus |
| Used by | QEMU, with `-global virtio-mmio.force-legacy=false` |

## Features

| Feature | Use |
|---|---|
| `VIRTIO_F_VERSION_1` | required |
| `VIRTIO_BLK_F_SIZE_MAX` | limits the size of a request |
| `VIRTIO_BLK_F_RO` | the disk is read-only |
| `VIRTIO_BLK_F_BLK_SIZE` | size of a block, 512 bytes without it |
| `VIRTIO_BLK_F_FLUSH` | the disk has a cache. Without it, a write is durable when it completes |

## Behaviour worth knowing

- There is one queue with up to 128 places. A request takes three of them, so 42 can be open at a time.
  Each covers at most 1 MiB in one piece of memory.
- A request that the device refuses is an error, and the disk stays usable.
- A device that answers what nobody has asked, or that wants a reset, is reset and never used again. Its
  open requests end with `BlockError::Gone`. Their buffers are never used again, because the device might
  still write to them.

## Not supported

Version 1 of the registers, which QEMU uses without the option above. Discard, several queues, and disks
that appear or change their size while the kernel runs.

## Sources

- Virtual I/O Device (VIRTIO) Version 1.2: 2.7 Split Virtqueues, 4.2 Virtio Over MMIO, 5.2 Block Device.
