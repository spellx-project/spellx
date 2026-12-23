<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0003: In-place devicetree walking and guarded 64 KiB kernel stack

## Summary

Replace the fixed-size devicetree node table with an allocation-free in-place
token iterator, restore the kernel stack to 64 KiB behind its guard page, and
add stack painting and interrupt-controller metadata to self-test output so
actual stack use and interrupt behavior are recorded on QEMU and the Galaxy
A30s.

## Motivation

`Fdt` previously materialised a `[Node; MAX_NODES]` table on the stack or in a
caller-provided value. The table grew to 1024 entries to accommodate the live
A30s firmware devicetree, making boot paths and recovery helpers carry large
stack frames and forcing the kernel stack up to 512 KiB. Kernel stacks should be
small, bounded and protected by a guard page, and a firmware devicetree should
not require a compile-time node count. Reporting peak stack use, timer
interrupts and controller information in the self-test record also makes the
64 KiB limit and interrupt path observable instead of assumed.

## Breaking changes

- `Fdt::nodes` returns a `Nodes` iterator that walks the flattened token stream
  instead of a slice. Callers that used `.len()`, `.iter()` or indexed the
  result must use iterator methods such as `.count()`, `.find()` or `.any()`.
- `Fdt::root` returns `Option<Node>` instead of panicking on an empty value.
- `FdtError::TooManyNodes` is removed and `FdtError::TooDeep` is added. The
  parser bounds nesting depth (`MAX_DEPTH = 32`) rather than node count.
- `Node` no longer caches phandle, MMIO or interrupt fields; those are computed
  from properties on demand. `Node::parent_name`, `Node::depth` and
  `Fdt::subtree` are added for consumers that previously followed parent
  indices through the node table.
- `class_irq::IrqController` gains an `info` method with a default
  implementation. `framework::irq::controller_info` reports the installed
  controller's name, version and grouping.
- The linker `.stack` section shrinks from 512 KiB to 64 KiB on both
  architectures. The existing 4 KiB guard page remains below the kernel stack
  and below the 32 KiB exception stack.

## Design

`Fdt::parse_into` validates the header, token stream, strings, offsets and depth
limit, then stores only the structural and strings slices. `Nodes` keeps the
ancestor state needed to resolve `#address-cells`, `#size-cells` and inherited
`interrupt-parent` while yielding nodes in pre-order. `Node::property` reads
properties directly from the token stream, so regions, MMIO, IRQ specifiers and
phandles work without a node table. `Fdt::subtree` starts the same iterator at a
node's saved token offset for framebuffer child searches. Path lookup and
phandle lookup are linear scans; runtime callers are limited to a few probe and
board setup lookups while the host build script operates on the smaller board
tree.

The kernel stack is 64 KiB and the exception stack remains 32 KiB. The linker
places an unmapped 4 KiB guard page below each. `framework::stack::paint` runs
at the start of boot and writes a pattern below the current stack pointer;
`peak_used` scans from the stack base for the lowest modified word. Self-tests
report `stack size=... peak=... pass=...`, the runtime boot fields, memory map,
installed interrupt controller version and grouping, timer frequency and
interrupt count, watchdog state and per-test pass flags. The A30s self-test
image uses the same recovery reason, S3C2410 watchdog, TWRP pmsg record and PMU
reset path as the probe so the record is captured after returning to TWRP.

## Alternatives

- Keeping a larger static node table in BSS was rejected because parsing would
  still need a sequential table for every consumer and would not remove the
  node-count limit.
- Allocating a node vector on the heap was rejected because devicetree parsing
  and early boot memory setup happen before the heap is available.
- Keeping the 512 KiB stack and only measuring it was rejected because the
  requirement is a bounded stack with a guard page and measured use near 64 KiB.
- Replacing the fixed node table with an in-place iterator but keeping cached
  per-node IRQ fields would require either a node table or repeated rescans;
  computing them from properties is simpler and keeps `Node` small.

## Drawbacks

Path and phandle lookups are O(nodes) and `Node::property` scans a node's
properties per query instead of using a precomputed table. Nesting deeper than
32 levels is rejected. Stack painting measures words written after boot paint
starts and can report a slightly conservative peak for frames active before
painting. Any future path with a frame larger than the 64 KiB stack will hit the
guard page instead of silently growing; callers must remain bounded.

## Migration

Boot, probe, framebuffer, pstore, timer, PSCI and memory code iterate
`fdt.nodes()` directly, use `parent_name()` where only a parent name was needed,
and pass an ancestor path stack in the device-window mapper. Tests count nodes
with `.count()` and obtain the root with `.expect("root node")`. The kernel
build script collects the board nodes once into a host `Vec`. Existing board
features and image formats are unchanged; the A30s embedded GIC node name is
aligned with the live firmware spelling so generated probe paths match both
trees.

## Testing

Host tests cover the 1501-node tree, excessive-depth rejection, parent names,
subtree walking, malformed devicetree input and all existing probe, pstore,
framebuffer and PSCI cases. Bare-metal clippy and builds run for both targets.
QEMU self-tests validate the new self-test telemetry including timer frequency,
timer interrupt count and a passing measured stack peak. The `selftest` A30s
image is run through the same verified flash, boot, return-to-TWRP and pstore
capture path as the probe, and the saved `pmsg-ramoops-0` record is inspected
for every required field.

## Open questions

None for this change; per-CPU stack painting would become necessary if
secondary CPUs execute Rust code.
