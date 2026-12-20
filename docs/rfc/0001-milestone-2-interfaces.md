<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0001: Milestone 2 interface changes

## Summary

Milestone 2 changes several internal interfaces and build commands. This RFC records the breaking changes to the framework MMIO API, kernel entry and boot context, probe API, `driver.toml` match schema and kernel board features.

## Motivation

The first milestone proved boot and serial output with a minimal framework. Milestone 2 needs checked MMIO access, typed register offsets, boot information from the boot backend, required-device failure handling, validated driver metadata and per-board driver selection. These changes cannot be made without updating the interfaces between the framework, kernel, drivers and build.

## Breaking changes

- `MmioRegion` accessors now return `Result` values. The error type has `OutOfBounds` and `Misaligned` variants. Callers must handle both errors, and a failed access disables only the offending device.
- Register access uses `Register8` and `Register32` types whose offsets are const generics, so alignment is checked at compile time. Drivers using raw offsets must move to typed registers.
- The kernel entry point receives a `BootContext` from the boot backend. `BootContext` carries `dtb: DtbSource` (`DtbSource::Firmware(addr)` or `DtbSource::Embedded`), `memory_map`, `command_line` and `boot_source`, and the boot backend passes it on both the AArch64 and RISC-V boards. The entry uses the firmware pointer when it is non-zero and has the FDT magic, otherwise it falls back to the board devicetree embedded by the kernel build.
- `probe::run` takes the require/optional device information from the board metadata and returns the first required device failure. The kernel logs failures, halts on a required failure and continues after optional failures.
- `driver.toml` replaces the `compatibles` array with `[[match]]` entries. Each entry is a devicetree compatible match or a bus ID match. Bus matches are validated but are not emitted into the runtime probe table until the bus cores exist.
- The kernel's driver crates are optional and selected with board features `qemu-virt-aarch64` and `qemu-virt-riscv64`, which enable `driver-pl011` and `driver-ns16550`. The default feature set is empty, so build, clippy and boot commands must pass a board feature.

## Design

The framework keeps the only `unsafe` code and exposes checked, typed operations. `MmioRegion` validates alignment and bounds before any volatile access. `Register8` and `Register32` encode the register offset in the type so a misaligned register cannot be constructed for the wrong width.

The boot backends on both boards build a `BootContext` and pass it to the kernel entry point. The entry takes the pointer the firmware passes (`x0` on AArch64, `a1` on RISC-V); a non-zero pointer with valid FDT magic selects `DtbSource::Firmware(addr)`, otherwise `DtbSource::Embedded` uses the board devicetree already embedded by `kernel/build.rs`. QEMU AArch64 with an ELF kernel passes no pointer and therefore uses the embedded tree; RISC-V QEMU passes `a1` and uses the firmware tree.

`driver.toml` metadata is parsed and validated by `tools/metadata`. The generated kernel board code uses the compatible matches and marks required devices from `device.toml`. Probe failures are written to the global error log. A required device failure causes the kernel to flush the log and halt. Optional failures leave the rest of the board usable.

## Alternatives

- Returning bare values from `MmioRegion` and panicking on bad offsets was rejected because drivers must not panic.
- Passing individual boot values to the kernel entry was rejected in favor of one `BootContext` type that can grow without changing the entry signature again.
- Keeping `compatibles` alongside `[[match]]` was rejected because two match formats would split validation and generation.

## Drawbacks

Drivers must propagate `Result` values from every MMIO access. The metadata schema and board features add build complexity, and kernel builds without a board feature produce no drivers.

## Migration

Existing drivers move from `compatibles` arrays in `driver.toml` to `[[match]]` entries with `compatible` fields. Register accesses move to `Register8` or `Register32` and propagate `MmioError`. Build, clippy and boot commands add `--features spellx-kernel/qemu-virt-aarch64` or `--features spellx-kernel/qemu-virt-riscv64`.

## Testing

Host tests cover the checked MMIO errors, typed registers, metadata validation and probe behavior with the framework fakes. Host clippy runs with `--features framework/test-support`. Both board targets are built, linted and booted in QEMU with their board feature.

## Open questions

- How runtime bus matches will be generated once the USB and PCIe bus cores exist.
- Whether `BootContext` should own parsed devicetree data or keep a pointer to the boot-provided or embedded blob for later milestones.
