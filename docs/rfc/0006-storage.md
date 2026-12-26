<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0006: Storage

The DMA types, the kernel tasks, the block class, virtio-blk, ranges, the partition table,
EROFS with LZ4, verification and handles for programs exist. The eMMC does not.

## Summary

Add a block device class, DMA buffers owned by the framework and handles for
ranges of a disk. The first driver is virtio-blk, so that everything above the
hardware is tested in QEMU on both architectures. The eMMC of the Galaxy A30s
follows, read-only at first.

## Motivation

The kernel reads files only from the initramfs. A system image, applications and
user data need a disk. The interface between a driver and a file system decides
several things that are expensive to change later: who owns a buffer while the
device writes to it, how a write becomes durable, and who may reach which part of
the disk.

## Breaking changes

- Drivers can receive a DMA allocator together with their other resources.
- The native ABI gains the handle types `Disks` and `Block`, the system calls
  `partition_open` and `block_size`, three ring operations and `ERR_DEVICE`.
- `init` receives a further handle.

Existing drivers, handles and system calls keep their behaviour.

## Design

### Layers

| Layer | Place | Task |
|---|---|---|
| File system | `storage/`, or a process for foreign media | names, directories, free space |
| Verification | `storage/` | checks each block of a read-only image against a hash tree |
| Block range | `storage/` | a partition or a part of one, with rights |
| Block class | `class/block/` | the interface every disk driver implements |
| Driver | `drivers/block/<name>/` | one controller |
| DMA buffers | `framework/` | the only part with `unsafe` |

Each layer sees only the one below it. A driver knows nothing about partitions,
and a file system knows nothing about the controller.

### Block class

A device reports its geometry once:

- block size, a power of two from 512 to 4096 bytes
- number of blocks
- largest request in blocks and the number of requests it accepts at a time
- whether it is read-only, has a volatile cache and supports discard

It accepts four requests:

| Request | Meaning |
|---|---|
| read | fill a buffer from consecutive blocks |
| write | store a buffer |
| flush | make every write that completed before this request durable |
| discard | the contents of these blocks are no longer needed |

Requests may complete in any order. A completed write is visible to later reads,
but it survives a power cut only after a flush. A
file system therefore orders its writes by waiting, not by the order in which it
submits them. This matches what disks do, so a driver never has to emulate more.

Errors are: out of range, read-only, not supported, device error and device gone.
A driver retries only where the hardware documentation asks for it. The layer
above decides about everything else.

### Buffer ownership

A request takes the buffer by value and the completion gives it back. This is the
central rule. A future in Rust can be dropped at any time, and a borrowed buffer
would then be free while the device still writes to it. With an owned buffer, a
dropped request leaves the buffer with the driver until the device has finished.

### DMA in the framework

`framework/` gets two types:

- A **DMA buffer** is a run of frames with an address for the CPU and one for the
  device. It is either given to the device or readable by the CPU, never both. The
  change between the two does the cache maintenance on hardware that is not
  coherent, such as the A30s.
- A **shared DMA area** holds descriptor rings that both sides use at the same
  time. The CPU reaches it only through volatile accessors, like registers.

A dropped buffer that the device still has is never used again, and a shared area is
never freed. Memory that is lost is better than memory that changes under its next
owner.

The device address has its own type that a driver can put into a descriptor or a
register but cannot create from a number. The allocator respects the address
width of the device. The devicetree says whether the device sees the data cache.

This does not make a wrong driver harmless. Without an IOMMU, a device can write
anywhere, and a driver that computes a wrong length corrupts memory although it
contains no `unsafe`. The types prevent the common mistakes: a freed buffer, a
missing cache flush and a made-up address. Boards with an IOMMU can enforce the
rest later without a change to drivers.

### Kernel tasks

The completion interrupt wakes the task that waits, as in the serial drivers. Every
CPU has two kernel threads, and each runs many asynchronous tasks:

- The **urgent** thread runs short work that others wait for, such as completing a
  request. An interrupt that wakes one of its tasks takes the CPU from a program or
  from the normal thread.
- The **normal** thread runs everything else. It takes turns with programs and gets the
  same time slice.

Tasks alone would be lighter, but one that computes for long would hold up all others.
Threads alone would need a stack for every request. Two threads per CPU are a starting
point that measurements may change.

A thread never loses the CPU while it holds a spin lock. A task stays on the CPU it was
started on.

### Block ranges and handles

The kernel reads the GUID partition table and creates one range per partition. A
range is an object with a first block, a length and rights. Accesses are checked
against the range before they reach the driver, and a smaller range can be made
from a larger one but never the reverse.

A `Block` handle stands for one range and carries `READ`, `WRITE`, `DUPLICATE` and
`TRANSFER`. A phone has more partitions than a process has places for handles, so `init`
does not get one for each. It receives a single `Disks` handle and opens partitions by
their number with `partition_open`, which also tells the name, the type, the identifier
and the size. A new handle never has more rights than the one for all disks. `init` passes
on only what a service needs, for example read access to one partition. There is no way to
name a disk without a handle.

A process uses a partition with three ring operations: `block_read`, `block_write` and
`block_flush`. The first two name a `Block` handle, a memory object, an offset in each and a
length. Data goes straight into the memory object without a copy, unless the device has too
few address lines to reach it. The memory object stays allocated until the request has
completed, even if the process has closed its handles or has ended. For the same reason, an
operation of a disk cannot be cancelled: the device may use the memory until the end.

An operation can be as long as the memory object, and the kernel splits it into requests. A
fixed number of urgent tasks on every CPU works on these operations. One task for each would
let a program use up the tasks of the kernel.

The partition table is input from outside. The parser checks both checksums,
rejects overlapping entries and entries beyond the end of the disk, and falls back
to the second copy when the first one is damaged.

### File system

The first file system is read-only and holds the system image and applications. It
reads EROFS, an existing format with tools for Linux, so images can be checked against
another implementation. The first version reads images without compression. LZ4 comes
next, with a decompressor written for the kernel in safe Rust. Zstandard may follow for
data that is read rarely, if space runs short.

It runs in the kernel, because the disks of the device itself hold data that the system
wrote. Media from elsewhere, such as a USB stick, may hold anything. A process with a
`Block` handle parses them, so an error in its parser stays outside the kernel.

The writable file system for user data gets its own RFC.

### Verification and encryption

A read-only system image is checked against a hash tree when a block is read, not
when the image is opened. This layer sits between the range and the file system,
and a block that does not match is a device error for everything above it.

The tree has the format of dm-verity in Linux with SHA-256 and stands behind the image.
`veritysetup` makes such trees, so they can be checked against another implementation as
well. The kernel needs the root and the number of blocks from a place that it trusts, such
as a signed boot image. It reads everything else from the disk, because a change there
leads to another root. The number is not one of these things: with a smaller one, a block
of hashes would pass for data.

The layer reads for the kernel only. A program that reads a partition through a ring gets
what is on the disk.

Encryption of user data is per file, so it belongs to the file system and not to
this RFC. The block layer only has to keep one promise for it: a buffer is never
read again after its completion, so it may hold ciphertext in place.

### Cache

The first version has no block cache. Every file system request reaches the disk.
A shared page cache comes with the first writable file system, because only then is
it clear which of its pages may be mapped into processes.

### virtio-blk

The virtio MMIO transport and the virtqueue are shared by all virtio devices, so
they become a bus crate, `bus/virtio/`. The block driver is a separate crate on top
of it.

- The transport matches `virtio,mmio` from the devicetree. One node exists per slot
  and most are empty, so a device ID of 0 is not an error.
- Only version 2 of the register layout is supported. QEMU offers it with
  `-global virtio-mmio.force-legacy=false`.
- The driver accepts `VIRTIO_F_VERSION_1`, `VIRTIO_BLK_F_RO`, `VIRTIO_BLK_F_FLUSH`,
  `VIRTIO_BLK_F_BLK_SIZE`, `VIRTIO_BLK_F_SIZE_MAX` and `VIRTIO_BLK_F_SEG_MAX`.
- The device is not trusted with memory safety. Descriptor indices and lengths that
  it returns are checked before use.
- One queue is enough. One queue per CPU can follow if measurements ask for it.

### eMMC on the Galaxy A30s

The vendor system names the controller `13500000.dwmmc0`, a Synopsys DesignWare
mobile storage host with Samsung additions. The host driver and the eMMC protocol
are separate crates, `drivers/mmc/` and `bus/mmc/`, because the protocol is the same
on every board.

The order of work is chosen so that an error cannot damage the phone:

1. Identify the card and read its size, using the clocks, pins and bus mode that the
   bootloader left behind.
2. Read blocks, and compare the partition table and the checksum of a known
   partition with the values that the vendor system reports.
3. Raise the bus speed. This needs clock and pin drivers.
4. Write, only to one partition that the board file names.

The driver starts read-only. The phone is a test device, so any partition may be
chosen except those of the bootloader, the modem and the calibration data, which never
get a writable handle. The choice is made from the partition table of the phone.

## Alternatives

- **Synchronous read and write calls.** They are simpler and enough for a boot
  loader, but every caller would block a CPU, and moving to requests later would
  change every file system.
- **Borrowed buffers.** They avoid moving ownership, but they are unsound when a
  future is dropped, unless the drop waits for the device.
- **Drivers in processes.** A crash would stay contained. The project keeps drivers
  in the kernel in safe Rust, and without an IOMMU a process with DMA is not
  isolated anyway.
- **A block service behind a channel.** Messages are limited to 256 bytes, so each
  request would cost two messages and a memory object. Rings already exist for this.
- **A memory-backed disk first.** It tests a file system, but neither DMA nor
  interrupts nor flushes. Host tests use one behind the same class.

## Drawbacks

- DMA types add `unsafe` code to the framework that has to be right on coherent and
  non-coherent hardware, and QEMU shows only the first.
- Owned buffers make simple callers longer.
- The eMMC driver depends on what the bootloader configured until clock and pin
  drivers exist.

## Migration

None. Nothing uses storage today. The initramfs stays the first file source and
starts the programs that mount a disk.

## Testing

- Host tests for the partition parser and the virtqueue with damaged input, and for
  the block class with a fake device that reorders, delays and fails requests.
- A test that drops a request in flight and checks that its buffer is not reused.
- QEMU selftests on both architectures: read a known pattern, write and read back
  from several CPUs at once, a read-only disk, a disk that disappears.
- A power cut test: QEMU logs every write and flush. For each point of the log, build
  disks with a random part of the writes since the last flush, and check that everything
  before that flush is there. Stopping QEMU would show nothing, because the host keeps
  writes that were never flushed.
- On the phone, steps 1 and 2 above before anything else, with the checksum as
  proof.
