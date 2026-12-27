<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Threat model

This page says against whom the kernel defends what, how it does that, and what it does not do yet. If a
change weakens something in the first table, it is a security problem.

## What is trusted

| Part | Why |
|---|---|
| The bootloader and the firmware | They run before the kernel and could change it. Nothing checks the kernel image |
| The initramfs | It has no signature. It is worth as much as the kernel image |
| The devicetree | It says where memory and devices are. A damaged one is refused, a wrong one is believed |
| `framework/` | It contains all `unsafe` code. A mistake there can break every promise on this page |
| The rest of the kernel, with the drivers | It is safe Rust, so a mistake should not damage memory, but it can give a program too much |
| Devices | There is no IOMMU, so a device that can use DMA can reach all memory |

Programs are not trusted, and neither is what is on a disk.

## A hostile program

The attacker can run any code as a program, make any system call and send any message. The program has the
handles that it was given, and other programs may help it.

| It tries to | What stops it |
|---|---|
| read or write the memory of the kernel or of another program | Every program has its own page tables. The kernel copies data itself and [never follows an address](programs.md#what-the-kernel-checks) from a program. Only whoever has started a program can [watch](programs.md#watching-a-program) it, or pass this right on |
| find data that somebody else left behind | Memory is filled with zeros before a program gets it, and the registers of a new program are zero |
| use an object that nobody gave it | Objects have no names. A number of a [handle](programs.md#handles) means something only in its own program, and nothing can add a right to a handle |
| keep something that was only lent | The [loan](programs.md#lending) ends for all copies, and memory disappears from the program |
| run code that it has written or received | No page is writable and executable, and mapped memory is never executable. New code comes only from an object with the right EXECUTE |
| change the kernel after finding a mistake in it | Code, constants and most page tables of the kernel are [read-only](ARCHITECTURE.md#protection), and all other memory is not executable |
| guess a key of another program | [Random numbers](ARCHITECTURE.md#random-numbers) come from several sources of noise, and the kernel forgets the key after every request |
| take all memory | Groups have limits, objects of the kernel count too, and the last 4 MiB are for the kernel alone |
| take all CPU time | The scheduler takes the CPU away after a time slice, and groups have shares |
| go on after it was ended | `kill` for a group ends every program in it, also those that they have started |

The selftest plays this attacker: programs call the kernel with random arguments, submit random rings,
take all memory and end each other. [Testing](testing.md) has more.

## A damaged or forged disk

The attacker can change every byte of a disk while the machine is off.

- Partition tables, file systems and compressed data are read by safe code that expects lies. The worst
  result is an error or wrong contents. Tests feed it random damage.
- An image with a hash tree is checked block by block while it is read, if whoever opens it knows the
  right hash of the root. Then every change is noticed, and no program starts from a changed block. The
  hash has to come from a place that the attacker cannot reach, and the kernel does not provide one.
- Without a hash tree, nothing notices a change, and nothing on a disk is encrypted. An older image
  passes with its older hash, so every update needs a new hash in that safe place.

## What the kernel does not do yet

Know these gaps before you rely on it:

- **Secure start:** neither the kernel nor the initramfs is checked. Whoever can write the boot partition
  has everything.
- **Random addresses:** the kernel and all programs lie at the same addresses each time.
- **Speculation:** nothing defends against attacks like Spectre. The Cortex-A73 of the Galaxy A30s
  is one of the CPUs that they work on.
- **Hidden channels:** programs can learn something about each other from the caches of the CPUs and of
  files, and from how long things take.
- **Devices:** a driver with a mistake, or a hostile device, can write anywhere through DMA.
- **Physical access:** whoever reaches the serial port sees the log and can start programs, and after a crash a part of it stays in memory that the
  next system can read.
- **Newer features of ARM CPUs:** pointer authentication, branch targets and memory tagging are not used.

## Reporting a problem

[SECURITY.md](../SECURITY.md) says how to report something that breaks a promise of this page.
