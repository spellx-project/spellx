<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0002: Runtime physical boot base and A30s probe

## Summary

Record the runtime physical image base in the kernel entry ABI so the linked
high virtual image works wherever S-Boot places the kernel payload. Carry the
original entry exception level and boot devicetree pointer in the boot context,
and add an `a30s-probe` image that persists those runtime values in ramoops
before requesting a PSCI reset.

## Motivation

The Galaxy A30s BOOT backup header records `kernel_addr = 0x10008000`, but that
Android boot v0 field does not by itself prove where S-Boot places the kernel
payload. The backup payload is the compiled uniLoader binary, and uniLoader
copies its embedded Image to `PAYLOAD_ENTRY = 0x90000000` and jumps there. A
SpellX image must therefore not depend on the linker physical base matching the
runtime load address. The same image also needs to report the actual load
address, entry exception level and boot devicetree pointer on hardware that has
no serial console.

## Breaking changes

- The AArch64 boot assembly enters `spellx_entry` with `x0` set to the
  devicetree pointer, `x1` to the runtime physical image base and `x2` to the
  entry exception level. The `entry!` macro and `framework::boot::start` take
  the same three arguments. RISC-V passes its runtime `_start` physical address
  and entry privilege value in the same registers.
- `BootContext` carries `kernel_physical_base`, `entry_el` and
  `boot_dtb_pointer`. The framework computes the kernel virtual offset from
  `__kernel_start - kernel_physical_base` at memory initialisation instead of
  reading the linker's fixed `__kernel_virt_offset` symbol.
- The AArch64 early page tables map the linked high virtual image range to the
  runtime physical base with 4 KiB pages and cover the image only up to the
  32 MiB linker assertion. The early identity map covers the first 512 GiB.
- `a30s-probe` is a new `spellx-kernel` feature; existing images and board
  features are unchanged.

## Design

AArch64 boot records `boot_image_start` with a PC-relative `adr`, captures the
original `CurrentEL` before dropping from EL2 to EL1 when needed, and keeps the
devicetree pointer from `x0`. It uses the runtime base for the boot stack and
the high-half mapping, and maps each 4 KiB page of the linked virtual kernel
range to `runtime_base + offset`. The linker physical base remains the
`device.toml` `kernel_load_address` used to build the Android boot image and
the generated linker script. Final section-granular page tables use the same
runtime offset, and frame reservation covers the runtime physical image range.

`a30s-probe` runs the normal boot, memory, framebuffer, board-probe and PSCI
initialisation, then writes a ramoops dmesg record containing the line:

```text
probe: runtime_base=0x... entry_el=... dtb_pointer=0x...
```

The line is also printed to the console and framebuffer console when
available. The record includes the early boot log after that line. If the
ramoops write fails, the probe prints the error and halts. Otherwise it prints
`probe: auto-reboot in <seconds>s`, waits for `auto_reboot_seconds` from
`device.toml` (default 5 seconds, overridden by `SPELLX_AUTO_REBOOT_SECONDS` at
build time), prints `probe: delay complete` and `probe: resetting through
PSCI`, and calls PSCI `SYSTEM_RESET`; if reset is unavailable or returns, it
prints the failure, writes the Samsung recovery reason and requests a PMU
`SWRESET` fallback, then halts. The delay uses `Timer::busy_wait` on the
architected counter without timer init or interrupts. After final device
mappings the probe also writes the Samsung recovery reason (`INFORM2`,
`INFORM3` and `SYSIP_DAT0`) and arms the S3C2410 watchdog so a hang resets back
to TWRP. It writes a persistent_ram record to TWRP's pmsg zone at `0x92404000`
and cleans cache lines before reset. The `auto-reboot` feature applies the
same delay and PSCI reset after normal kernel initialisation when enabled. PSCI
`SYSTEM_RESET` requests a firmware warm reset rather than a power-off, but
retention across this phone's S-Boot reset path is still under hardware test,
and a power loss clears the record.

`format_probe_line` in the framework keeps the probe text and its fixed buffer
logic host-testable. The existing pstore record writer provides the Linux
pstore `persistent_ram_buffer` header and `====0.000000-D\n` prefix.

## Alternatives

- Keeping the link-time physical base and relying on the backup `kernel_addr`
  was rejected because the backup header does not prove S-Boot placement.
- Passing a pointer to a packed boot structure in one register was rejected in
  favor of explicit arguments for the runtime base and entry exception level;
  the entry ABI is internal and the three values are already in caller-saved
  registers.
- Making the probe a boot argument was rejected because the embedded devicetree
  path has no kernel command line; test behavior uses kernel features and board
  metadata, with `SPELLX_AUTO_REBOOT_SECONDS` as a build-time override.
- Printing the probe values only to the framebuffer was rejected because the
  handover display may not be readable or present; ramoops persists the values
  for TWRP or Linux to read.

## Drawbacks

The early high mapping now builds 4 KiB L3 tables instead of one 1 GiB block,
adding a small amount of boot assembly and 17 L3 table pages reserved in
`.bss.boot`. With a successful reset, the probe can boot repeatedly after the
configured delay because the BOOT partition still contains the probe image,
and ramoops retention across S-Boot
reset on the A30s remains unverified until hardware testing.

## Migration

Boot assembly must supply the runtime physical base in the second entry argument
and the entry exception level in the third. Code that constructs `BootContext`
receives the new fields from the boot backend. Existing A30s boot and selftest
images continue to use the same `galaxy-a30s` feature; build the probe with
`--features galaxy-a30s,a30s-probe`.

## Testing

Host tests cover the boot context runtime fields and probe line formatting.
`scripts/run-qemu-aarch64-relocated.sh` patches the AArch64 ELF entry and
`PT_LOAD` physical addresses by `+0x02000000` and boots the relocated image in
QEMU. `scripts/run-qemu-probe.sh` verifies the probe output and ramoops record
status under QEMU, where PSCI reset is unavailable and the fallback halt is
expected. The host clippy matrix, bare-metal builds for both architectures,
QEMU boot and selftest scripts, and the A30s boot image builder validate the
remaining paths.

## Open questions

- What runtime physical base and entry exception level S-Boot actually uses on
  the Galaxy A30s; the probe image answers this on hardware.
- Whether S-Boot or its warm reset path preserves the ramoops bytes.
