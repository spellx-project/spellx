<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0006: Storage

This is a proposal. Nothing in it is implemented, and the open questions at the
end need an answer first.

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
- The native ABI gains a handle type `Block` and two ring operations.

Existing drivers, handles and system calls keep their behaviour.

## Design

### Layers

| Layer | Place | Task |
|---|---|---|
| File system | open question 1 | names, directories, free space |
| Verification | `kernel/` | checks each block of a read-only image against a hash tree |
| Block range | `kernel/` | a partition or a part of one, with rights |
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
| write | store a buffer, optionally durable before it completes |
| flush | make every write that completed before this request durable |
| discard | the contents of these blocks are no longer needed |

Requests may complete in any order. A completed write is visible to later reads,
but it survives a power cut only after a flush, or if it was marked durable. A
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

The device address has its own type that a driver can put into a descriptor or a
register but cannot create from a number. The allocator respects the address
width of the device.

This does not make a wrong driver harmless. Without an IOMMU, a device can write
anywhere, and a driver that computes a wrong length corrupts memory although it
contains no `unsafe`. The types prevent the common mistakes: a freed buffer, a
missing cache flush and a made-up address. Boards with an IOMMU can enforce the
rest later without a change to drivers.

### Requests from interrupts

The completion interrupt wakes the task that waits, as in the serial drivers. The
executor runs one future per CPU today, so the kernel needs a way to run several
storage tasks at once. This proposal adds a small fixed set of kernel tasks that
the scheduler treats like threads, instead of a second scheduler for futures.

### Block ranges and handles

The kernel reads the GUID partition table and creates one range per partition. A
range is an object with a first block, a length and rights. Accesses are checked
against the range before they reach the driver, and a smaller range can be made
from a larger one but never the reverse.

A `Block` handle carries `READ`, `WRITE`, `DUPLICATE` and `TRANSFER`. `init`
receives the handles of all partitions and passes on only what a service needs,
for example read access to one of them. There is no way to name a disk without a
handle.

A process reads and writes with two new ring operations, `block_read` and
`block_write`. They name a `Block` handle, a memory object, an offset in each and a
length. Data goes straight into the memory object without a copy. The memory
object stays allocated until the request has completed, even if the process ends
first.

The partition table is input from outside. The parser checks both checksums,
rejects overlapping entries and entries beyond the end of the disk, and falls back
to the second copy when the first one is damaged.

### Verification and encryption

A read-only system image is checked against a hash tree when a block is read, not
when the image is opened. This layer sits between the range and the file system,
and a block that does not match is a device error for everything above it.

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
4. Write, only to one partition that the board file names and that holds nothing
   else.

The driver starts read-only. Writing needs an entry in `device.toml`, and the
partitions of the bootloader, modem and calibration data never get a writable
handle.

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
- A power cut test: stop QEMU at a random point during writes, start it again and
  check that everything before the last completed flush is there.
- On the phone, steps 1 and 2 above before anything else, with the checksum as
  proof.

## Open questions

1. **Where does the file system run?** In the kernel as a safe Rust crate, or in a
   process that holds a block handle. The kernel is faster, and the planned Linux
   layer can use it without extra switches. A process keeps a parser of foreign
   data out of the kernel and can be restarted. Proposed: in the kernel, with the
   block handle in the ABI anyway, so that a process can serve other formats.
2. **Which file system comes first?** A small read-only one for the system image, or
   a writable one for user data. Proposed: the read-only one, because it needs no
   allocation, no journal and no write path, and because the image format of the
   application bundles can be the same.
3. **An existing on-disk format or a new one?** An existing format such as EROFS has
   tools and can be checked against Linux. A new one fits exactly but needs its own
   tools. Proposed: read an existing format for the image, and decide about the
   writable file system in its own RFC.
4. **Which partition of the A30s may be written?** It has to be one whose contents
   may be lost. Until it is named, the driver stays read-only.
5. **Kernel tasks.** Threads in the scheduler as proposed, or an executor with many
   futures per CPU. The second one is lighter, but it needs its own answer for
   priorities and preemption.
