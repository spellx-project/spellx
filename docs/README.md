<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Documentation

| You want to | Read |
|---|---|
| see it run | [Try it](../README.md#try-it) |
| understand the kernel | [Architecture](ARCHITECTURE.md) |
| understand what programs can do | [Programs and handles](programs.md) |
| know what it protects against | [Threat model](threat-model.md) |
| write a program | [Writing a program](writing-a-program.md) |
| write a driver | [Writing a driver](writing-a-driver.md) |
| bring the kernel to another board | [Adding a board](adding-a-board.md) |
| test a change | [Testing](testing.md) |
| run it on a Galaxy A30s | [Galaxy A30s](devices/galaxy-a30s.md) |
| send a change | [Contributing](../CONTRIBUTING.md) |
| know why something is the way it is | [Design decisions](rfc/README.md) |

## Reference

- [System calls](system-calls.md): every call, right and error
- [Rings](rings.md): every operation and the layout in memory
- [Screen, keys and serial port](console.md)
- [Boot images](../tools/bootimg/README.md)
- [Interface definitions](../idl/README.md)

**Drivers.** Serial ports: [PL011](drivers/serial/pl011.md), [NS16550](drivers/serial/ns16550.md).
Interrupts: [GICv2](drivers/irq/gic-v2.md), [GICv3](drivers/irq/gic-v3.md),
[PLIC](drivers/irq/plic.md). Disks: [virtio](drivers/block/virtio-blk.md). Watchdogs:
[Samsung](drivers/watchdog/s3c2410.md).

**Chips.** [Exynos 7904](../chips/exynos7904/README.md)

## Words

| Word | Meaning |
|---|---|
| board | a machine that the kernel can be built for, a folder in `devices/` |
| channel | a pair of ends through which programs send messages and handles |
| class | what all drivers of one kind have in common, such as `block` or `serial` |
| framework | the only part of the kernel that may contain `unsafe` code |
| group | programs that are limited, measured and ended together |
| handle | a number that stands for an object of the kernel and for the right to use it |
| initramfs | the archive with the first programs, which is loaded together with the kernel |
| memory object | memory that programs can map and share |
| range | a partition or another part of a disk |
| ring | shared memory through which a program asks for many things and waits for all of them at once |
| selftest | the tests that run inside the kernel |
| task | work of the kernel itself. Programs are not tasks |
