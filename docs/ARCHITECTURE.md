<!-- SPDX-License-Identifier: GPL-2.0-only -->

# Architecture

This document describes the design of SpellX. The framework and driver layer are implemented, including checked MMIO, boot context, driver metadata, physical and virtual memory, traps, interrupt controllers, timers and the interrupt-driven executor. The kernel services layer implements generation-checked handles, channels, events, memory objects, process creation, a cooperative scheduler, per-process user page tables and the native user-mode system call ABI; the energy-aware scheduler and Linux compatibility layer remain design work. When the code and this document disagree, the code is right and this document must be fixed.

## Overview

SpellX is a framekernel written in Rust for AArch64 and RV64 systems.

### Framekernel definition

A framekernel runs the kernel in a single address space, as in a monolithic kernel. Unlike a monolithic kernel, only the framework may contain `unsafe` code:

- There is one address space. All kernel components run together with no context switch between subsystems.
- `framework/` is the only place that may use `unsafe`. It wraps every hardware and memory primitive in typed objects, such as `MmioRegion`, `Irq`, `BootContext`, `Frame` and the executor.
- Every other crate, drivers included, is safe Rust compiled with `#![forbid(unsafe_code)]`. It can only use the typed objects it is given at boot or probe time.
- Components talk to each other through typed interfaces only. They do not reach into each other's memory or hardware state.

This keeps the cost of a monolithic kernel while limiting the code that has to be trusted to a small, reviewable core.

The framework's `unsafe` code may be split into several crates under `framework/`. Each such crate must be explicitly allowlisted in `ci/unsafe-allowlist` as a directory prefix. `scripts/check-unsafe.sh` scans tracked Rust sources for the standalone `unsafe` token and `allow(unsafe_code)` attributes, and tracked `Cargo.toml` files for `unsafe_code = "allow"`. Every match must live under an allowlisted prefix. CI fails on unsafe code anywhere else. Every unsafe block carries a SAFETY comment.

## Layers

| Layer | Crate or directory | Responsibility |
|---|---|---|
| Framework | `framework/` | Boot, physical and virtual memory, traps, interrupt dispatch, timers, MMIO and interrupt resources, FDT parsing, PSCI calls, framebuffer text console, pstore ramoops, executor, probe, logging, test fakes; the only `unsafe` code |
| Kernel | `kernel/` | Board policy, memory and driver bring-up, handle and object tables, channels, events, memory objects, spawn, scheduler, user-mode entry and selftest scenarios |
| Driver classes | `class/<class>/` | Traits every driver of a kind implements, `class/serial/`, `class/irq/` and `class/watchdog/` |
| Drivers | `drivers/<class>/<name>/` | One crate per driver, for example serial, interrupt controller and watchdog drivers |
| Buses | `bus/` | Future bus cores such as `usb-core` and `pci-core`, one crate each |
| Chips | `chips/` | SoC descriptions shared by all boards with a given SoC, such as `chips/exynos7904/` |
| Devices | `devices/<name>/` | One board: its `device.toml`, devicetree and board-specific glue |
| Metadata | `tools/metadata/` | Host crate that parses and validates `device.toml` and `driver.toml` and generates driver tables at build time |
| Boot image tool | `tools/bootimg/` | Host crate that parses, validates and builds Android boot images and validates arm64 Linux Image headers |
| IDL | `idl/` | Interface definitions and the generator for kernel traits, client libraries and docs |
| Driver docs | `docs/drivers/` | Per-driver notes: supported devices, registers used and hardware references |
| RFCs | `docs/rfc/` | Short design records for breaking changes, with `0000-template.md` as the template |

## Discovery and binding

SoC devices are described in the devicetree and bound at build time through `driver.toml` matches. Buses such as USB and PCIe enumerate devices at runtime later, through their bus cores.

A driver declares its bindings with `[[match]]` entries in `driver.toml`. Each entry is either a devicetree compatible string or a set of bus IDs:

```toml
[[match]]
compatible = "arm,pl011"

[[match]]
bus = "usb"
vendor = 0x1234
product = 0x5678
class = 0x0a
```

The schema is defined and validated now by `tools/metadata`. Validation rules:

- A devicetree match requires a nonempty `compatible` string and cannot carry bus fields.
- A bus match requires `bus` equal to `"usb"` or `"pci"`, plus `vendor` at most `0xffff`, `product` at most `0xffff` and `class` at most `0xffffff`.
- A match is either a compatible match or a bus match, never both or neither.

The match table is generated at build time. Compatible matches are emitted into the static probe table. Bus matches are validated and recorded, but they are not generated into the runtime probe table until the bus cores exist. There is no USB or PCIe code yet.

For devicetree matches, the build combines the board description with every driver description into a static table. Probe order follows the devicetree dependency graph, and a dependency cycle is a build error rather than a runtime discovery.

## Drivers

### Classes and drivers

A driver class defines the interface a device kind exposes to the kernel. `class/serial/` defines the `Serial` trait with asynchronous `write` and `read` methods returning futures with a `Result` and byte count. `class/irq/` defines the `IrqController` trait for interrupt controllers: mapping a devicetree interrupt specifier, enabling, disabling, setting priority, claiming and acknowledging an interrupt and signalling end of interrupt. `InterruptSpecifier` carries the raw devicetree interrupt cells. `class/watchdog/` defines the `Watchdog` trait with asynchronous `start`, `stop` and `pet` methods. The traits are currently written by hand in the same shape the IDL will generate.

A driver lives in its own crate under `drivers/<class>/<name>/`. Each driver has a `driver.toml` that records its name, class, `[[match]]` entries, the resources it needs (`mmio`, `mmio2`, `irq`), its quirks and the hardware documents it was written from. Serial drivers implement `Serial`: PL011 for `arm,pl011`/`arm,primecell`, NS16550 for `ns16550a`/`ns16550`. Interrupt controller drivers implement `IrqController`: GICv2 for `arm,cortex-a15-gic`/`arm,gic-400`, GICv3 for `arm,gic-v3` and PLIC for `riscv,plic0`/`sifive,plic-1.0.0`. The S3C2410 watchdog driver implements `Watchdog` for `samsung,exynos8-wdt` and `samsung,s3c6410-wdt` (`docs/drivers/watchdog/s3c2410.md`). Per-driver documentation lives in `docs/drivers/`.

Drivers are safe Rust. They do not use `unsafe`, `panic!`, `unwrap`, `expect` or slice indexing. Every failure is returned as an error. Hardware is accessed only through the framework's safe `MmioRegion`, `Irq` and controller interfaces, which are passed to the driver at probe time or installed by generated board code. No driver touches an interrupt controller directly; drivers await their own `Irq` object and the framework dispatches the controller.

### Driver quirks

Hardware quirks are declared in `[[quirks]]` entries in `driver.toml` and must be scoped, documented and tested:

```toml
[[quirks]]
name = "fifo-stuck"
documentation = "docs/drivers/serial/example.md#fifo"
test = "fifo_stuck_is_worked_around"
family = "ns16550"
```

The schema requires every quirk to have a nonempty `name`, `documentation` and `test`, and exactly one selector: `ids` as a nonempty array of strings, or `family` as a nonempty string. Validation rejects missing documentation or test fields and rejects entries with both selectors or neither. Quirks apply only to the explicit IDs or the named family they select. The PL011, NS16550, GICv2, GICv3 and PLIC drivers declare no quirks today. Quirk metadata is parsed and validated by the metadata crate and consumed during the kernel build. `scripts/check-quirks.sh` runs `cargo test --list` for every driver with quirks and fails in CI when a quirk names a test that does not exist.

## Buses

Buses are their own layer. Future bus cores such as `usb-core` and `pci-core` live in separate crates under `bus/`. A controller driver for a bus and a device driver attached to that bus are separate crates with explicit dependencies between them. They do not share a crate or reach into each other's internals.

DMA buffers used by bus drivers are owned through framework types, so drivers never construct raw DMA addresses or manage memory mappings directly.

This layer is currently documentation only. There are no USB or PCIe crates or runtime enumeration yet.

## GPU

GPU support is currently documentation only. `class/gpu/` is the interface between the kernel and GPU drivers. Kernel GPU drivers live in `drivers/gpu/<name>/` and cover GPU memory, DMA ownership, submission, scheduling and synchronization.

Userspace GPU drivers such as a Vulkan driver, shader compiler or command generation library receive GPU buffers only as handles from the kernel. They never get MMIO access or DMA control. The GPU MMU confines device access to the buffers a process was given. Whether the user space side follows Mesa or a native implementation is deferred.

## Interfaces, IDL and RFCs

The IDL lives in `idl/` and generates kernel traits, client libraries and documentation from interface definitions. Internal interfaces and the IDL are unstable before 1.0.

A breaking change to an internal interface or the IDL requires a short RFC in `docs/rfc/` using `docs/rfc/0000-template.md`. The commit that introduces the breaking change must mark it in the commit message with the RFC number, for example `RFC 0001`. `docs/rfc/0001-driver-metadata-and-boot-context.md` records the interface changes that introduced checked MMIO, boot context and driver metadata.

## Privilege modes and boot flow

### AArch64

The kernel runs at EL1. QEMU and physical bootloaders may enter at EL1 or EL2. The image starts with a 64-byte arm64 Linux Image header whose branch reaches the boot code, so Android bootloaders can enter at the image start while QEMU's ELF loader enters at the same physical symbol. The bootloader passes the devicetree pointer in `x0`. On an EL2 entry, the boot assembly sets `HCR_EL2.RW` so EL1 executes in AArch64 state, enables EL1 access to the physical counter and timer with `CNTHCTL_EL2`, clears `CNTVOFF_EL2` and `CPTR_EL2`, sets `ELR_EL2` to the EL1 entry point and `SPSR_EL2` to EL1h with interrupts masked, then returns with `eret`. At EL1 the boot code records the runtime physical image base with a PC-relative `adr` of `boot_image_start` and keeps the entry EL from `CurrentEL` and the devicetree pointer. It enables FP and SIMD access through `CPACR_EL1`, installs the boot stack, clears BSS and builds minimal boot page tables: a 512 GiB identity map in TTBR0 so runtime code, early pstore writes and the firmware devicetree stay reachable before the final tables replace it, and a TTBR1 mapping because the linker physical base may differ from the runtime load address. TTBR1 maps the linked high virtual image range to the runtime physical base with 4 KiB pages; the linker asserts the image is at most 32 MiB so it fits the early tables, and each page maps to `runtime_base + offset`. After enabling the MMU it passes the devicetree pointer, runtime physical base and entry EL to `spellx_entry` at the high-half entry point. The linker physical base remains the boot-image header value from `device.toml`. The framework then installs final section-granular page tables in TTBR1 and clears TTBR0, using the runtime physical base to derive the virtual offset. The boot output logs `boot: mode=EL1`.

### RISC-V

The kernel runs in S-mode under OpenSBI, which starts in M-mode and enters the kernel at physical `0x80200000` with the devicetree pointer in `a1`. The boot assembly keeps that pointer, builds a minimal Sv39 root with a 1 GiB identity gigapage for `0x80000000` and a 1 GiB high mapping for the kernel window, writes `satp`, flushes the TLB and jumps to the high-half entry point. The framework then installs final section-granular Sv39 page tables, clears `sstatus.SUM` and `sstatus.MXR` and activates the new root with `sfence.vma`. SBI calls provide early console output for faults that occur before the serial driver probes and provide the timer fallback when Sstc is absent. The QEMU RISC-V firmware passes a devicetree pointer in `a1`, so that boot path uses the firmware tree. The boot output logs `boot: mode=S`.

### Devicetree source

The boot entry takes the pointer the firmware passes (`x0` on AArch64, `a1` on RISC-V). The board description can prefer the firmware tree or the embedded tree with its devicetree `/chosen` `spellx,boot-source` property; the firmware tree is preferred by default. If it is non-zero, has the FDT magic `0xd00dfeed` and passes size and structure validation, the source is `DtbSource::Firmware(addr)` and the firmware blob is copied into a stable buffer. Otherwise, or when the firmware tree is rejected, the source is `DtbSource::Embedded`, using the board devicetree compiled by `kernel/build.rs`. QEMU AArch64 with an ELF kernel passes no pointer and uses the embedded tree; QEMU RISC-V passes `a1` and uses the firmware tree; physical bootloaders pass `x0` and use the firmware tree, as the Galaxy A30s requests. Reserved-memory children of the selected devicetree are excluded from the frame allocator.

## Memory layout and protection

### Physical memory

The frame allocator manages 4 KiB frames over `BootContext.memory_map`. It normalises unsorted and overlapping regions and maintains counters for total, free, reserved and used frames. It never hands out the kernel image (derived from the runtime kernel physical base and linker symbols), the firmware devicetree, the initramfs (`linux,initrd-start` and `linux,initrd-end` in `/chosen`), every reserved-memory child region of the selected devicetree, the board description reserved regions or the ramoops region. Allocated frames are zeroed before being handed out. `Frame` and `FrameRange` are owned values that return frames to the allocator on drop, so double free cannot be constructed. The allocator bitmap covers up to 131072 frames (512 MiB of 4 KiB frames) across at most 32 memory regions.

The kernel heap is a global allocator on top of the frame allocator: an allocation requests contiguous frames, returns a pointer through the direct map and frees the same range on deallocation. Out-of-memory formats a message into a stack buffer, writes it to the console and ramoops and then panics.

### Virtual memory

Both architectures use 4 KiB pages and place the kernel in the upper half of the address space:

| Item | AArch64 | RISC-V |
|---|---|---|
| Translation | 4-level, 48-bit VA | Sv39, 39-bit VA |
| Kernel virtual base | linker physical base + `0xffff800000000000` | `0xffffffc080200000` |
| Linker physical base | `kernel_load_address` from `device.toml` (`0x40000000` on QEMU virt, `0x10008000` on Galaxy A30s) | `0x80200000` |
| Runtime physical base | PC-relative `boot_image_start` address in early boot | Link-time `0x80200000` (OpenSBI load address) |
| Direct map base | `0xffff800080000000` | `0xffffffc100000000` |
| Device window base | `0xffff801000000000` | `0xffffffc200000000` |

The AArch64 linker physical base is selected at build time from the board's `device.toml` `kernel_load_address` and substituted into the generated linker script; it remains the boot-image header value. Early boot derives the runtime physical image base from a PC-relative address and maps the linked high virtual image to that base, so the final virtual offset is computed from `__kernel_start - kernel_physical_base` instead of a fixed constant; KASLR is not implemented. The RISC-V boot assembly passes its runtime `_start` address as `kernel_physical_base`, matching the fixed `0x80000000` gigapage window mapped in early boot. The direct map covers RAM as read-write non-executable. MMIO regions from the devicetree are mapped in the device window and `MmioRegion` routes device accesses through that window. Ramoops writes go through the direct map because the fault and panic paths cannot depend on device-window setup.

Per-section mappings are:

- `.text`: read and execute.
- `.rodata` and `.got`: read-only, non-executable.
- `.data` and `.bss`: read-write, non-executable.
- Kernel stack: 64 KiB read-write, non-executable, with an unmapped 4 KiB guard page below it.
- Exception stack: 32 KiB read-write, non-executable, with an unmapped 4 KiB guard page below it.
- Device regions: AArch64 uses MAIR Attr1 `Device-nGnRE`; RISC-V uses Svpbmt `PBMT=2` (I/O) when the devicetree advertises `svpbmt`, otherwise normal read-write non-executable mappings.

`Mapping` has only `ReadOnly`, `ReadWrite`, `ReadExecute` and `Device` variants, so a writable and executable mapping cannot be constructed. On AArch64 `SCTLR_EL1.WXN` is set. Kernel mappings set `UXN`; user mappings are given `PXN`. `FEAT_PAN` is detected at boot; when present `SCTLR_EL1.SPAN` and `PSTATE.PAN` are enabled, and on ARMv8.0 CPUs without PAN the kernel continues with `pan=off` instead of failing. RISC-V keeps `sstatus.SUM` and `sstatus.MXR` clear. The kernel logs the active protections as `protections: wxn=... uxn=... pxn=... pan=...` on AArch64 or `protections: wx=... sum=... mxr=... svpbmt=...` on RISC-V.

## Exceptions and faults

### AArch64

The framework installs a 2 KiB aligned `VBAR_EL1` vector table. Every synchronous, IRQ and SError entry saves the full integer register file, the interrupted stack pointer, `ELR_EL1` and `SPSR_EL1` on the dedicated exception stack, then calls the Rust exception entry. IRQ entries dispatch the interrupt controller and return. Synchronous entries decode `ESR_EL1` exception class and `FAR_EL1`: data abort, instruction abort, alignment, SError and undefined instruction are distinguished, and the abort reason is decoded as translation, access flag, permission, external or alignment.

### RISC-V

The `stvec` handler saves the full integer register file, the interrupted stack pointer, `sepc` and `sstatus` on the dedicated exception stack and calls the Rust exception entry. `scause` distinguishes interrupts from exceptions and `stval` supplies the fault address or instruction bits. Supervisor timer interrupts are routed to the timer module and supervisor external interrupts to the interrupt controller; exceptions report instruction address misaligned, instruction access fault, illegal instruction, breakpoint, load/address misaligned, load access fault, store/address misaligned, store access fault, environment call from S-mode, instruction page fault, load page fault and store page fault.

### Fault reporting

Every kernel fault produces one readable line such as `fault: data abort (permission) at 0xffff800040005000 pc=0xffff800040016b08 mode=EL1`, followed by a register dump. The report is written to the console and to the ramoops record, and then the kernel halts like a panic. If no console writer is registered, RISC-V falls back to the SBI console.

## Interrupts

Interrupt controllers implement `class_irq::IrqController`. `InterruptSpecifier` carries the devicetree interrupt cells; `map_interrupt` translates them into controller interrupt numbers, and `enable`, `disable`, `set_priority`, `claim` and `eoi` control delivery. `info` reports a controller description, including GIC version and grouping, with a default for test controllers. `framework::irq` installs the controller selected by the generated board probe code. `Irq` is the driver-facing handle: `Irq::wait` returns a future that registers a waker in a slot table, enables the line through the controller and completes when the trap handler wakes that slot. `Irq::enable`, `disable` and `set_priority` forward to the controller.

On an IRQ trap, the framework claims interrupts from the controller in a bounded loop. The timer's interrupt is handed to the timer module. Other claimed interrupts disable the line at the controller, wake the waiting `Irq` slot and signal end of interrupt, so drivers never touch controller registers. The PL011 and NS16550 serial drivers await their `Irq` for transmit and receive readiness; the GICv2, GICv3 and PLIC drivers provide the controller implementations documented in `docs/drivers/irq/`.

## Time and executor

`Timer` provides a monotonic `now()` and an asynchronous `sleep(duration)`. On AArch64 the counter and frequency come from `CNTPCT_EL0` and `CNTFRQ_EL0`; the EL1 physical timer interrupt is taken from the devicetree timer node (PPI 14, INTID 30 on QEMU virt) and programmed through `CNTP_CVAL_EL0` and `CNTP_CTL_EL0`. On RISC-V the timebase frequency comes from the devicetree `/cpus` node and the counter from `rdtime`; Sstc `stimecmp` is used when the devicetree advertises `sstc`, otherwise the SBI `TIME` extension sets the timer. The timer is tickless: the framework keeps up to eight sleep waiters and programs only the earliest future deadline, disables the timer when no waiter remains and skips already-expired active waiters so the interrupt cannot fire in a tight loop.

The executor has a 64-entry run queue and real wakers. Waking a task pushes its id into the run queue; `block_on` polls the future and waits for a wake. When no task is ready, it masks interrupts, rechecks the wake flag and run queue, executes `wfi` and unmasks interrupts, so an interrupt between the check and sleep cannot be lost. There is no periodic tick and no busy polling in the executor. The 100 ms sleep selftest measures about 102.9 ms on AArch64 and 102.7 ms on RISC-V QEMU.

## Framework, boot and devices

### Devicetree binding and board description

A board is described by `devices/<name>/device.toml` and a devicetree source file. The devicetree lists the devices present on the board with their MMIO regions, interrupts and `compatible` strings. `device.toml` names the board and architecture, points at the devicetree, and can override driver bindings or disable individual drivers with `disabled_drivers` and `[overrides]`. It also declares required devices in `[required]`; the console is required on the QEMU boards:

```toml
[required]
console = "/pl011@9000000"
```

At build time the board description and driver descriptions are combined through `tools/metadata` into a static driver table. Compatible matches bind devicetree nodes to drivers, and probe order is derived from the devicetree dependency graph. If a required device fails to probe, the failure is logged and the kernel writes the probe error directly into the ramoops record before halting. Optional device failures are logged and probing continues.

The generated board description also carries the board's reserved-memory regions, ramoops fallback and devicetree preference. At runtime the firmware devicetree is preferred for ramoops, and the board description is used when the firmware devicetree has no ramoops node. This lets a RISC-V QEMU run under OpenSBI, which supplies a firmware devicetree without the board reserved-memory node, still persist a valid ramoops record. The Galaxy A30s board description supplies a 2 MiB ramoops region at `0xba400000` with `record-size = 0x40000` and `console-size = 0x100000`, and no `pmsg-size`, matching the Linux ramoops layout: dmesg record zones fill the region from base through `size - console_size`, followed by the console zone at the end.

### Framework support

The framework provides the parts drivers and tests rely on:

- **FDT:** selects the firmware or embedded devicetree, validates the firmware blob and walks the flattened token stream in place without a fixed node table or heap allocation. `Nodes` keeps only the current ancestor depth state and exposes compatible strings, MMIO regions, interrupt specifiers and reserved-memory children; nesting is bounded by `MAX_DEPTH`. Reserved-memory ranges are excluded from the frame allocator.
- **Resources:** `MmioRegion` for typed register access, `Irq` for interrupt lines and `mmio2` for a second MMIO frame such as a CPU interface or redistributor. Drivers receive them from `probe`; missing resources are reported as driver errors.
- **Checked MMIO:** `MmioRegion` accessors return `Result` values with `MmioError::OutOfBounds` and `MmioError::Misaligned`. `Register8` and `Register32` carry their register offset as a const generic, so register alignment is checked at compile time. An MMIO error disables only the offending device; other devices continue to probe.
- **Probe:** matches devices to drivers and creates each driver with its resources. `probe::run` returns the first required device failure so the kernel can decide whether to halt.
- **Boot context:** the boot backend for both boards constructs a `BootContext` and passes it to the kernel entry point. It carries `dtb: DtbSource`, `memory_map`, `command_line`, `boot_source`, `board: BoardDescription`, `reserved_memory`, `initramfs`, `ramoops`, `kernel_physical_base`, `entry_el` and `boot_dtb_pointer`.
- **PSCI:** parses the `/psci` node `method` from the firmware devicetree and issues `smc` or `hvc` calls for `SYSTEM_RESET`, `SYSTEM_OFF`, `CPU_ON`, `CPU_OFF`, `AFFINITY_INFO` and `VERSION`. The selftest path parks secondary CPUs through PSCI and resets the system when no serial console is present.
- **Interrupts and timers:** controller installation, `Irq` waiters, trap dispatch, timer counter and tickless sleep are described above.
- **Executor:** runs the futures returned by asynchronous driver methods with real wakers and WFI idle sleep.
- **Stack measurement:** boot paints the unused part of the 64 KiB kernel stack and self-tests report the peak touched usage against its size. The kernel and 32 KiB exception stacks each keep an unmapped 4 KiB guard page below them.
- **Log and console:** an early log buffer records boot output for records and faults, and every console write is also appended to the ramoops console zone in Linux pstore format. Output goes to a serial console when a serial driver probes. The framework also provides a text console over a `simple-framebuffer` node (`framework::framebuffer`, see `docs/framebuffer.md`); the kernel installs it before board probe using the selected firmware devicetree, falling back to the embedded board devicetree when the firmware handover node is not a `simple-framebuffer`.
- **Panic records:** the panic handler and fault handler format their message and the global error log to the registered console and write a Linux pstore ramoops record: a `persistent_ram_buffer` header with signature `0x43474244`, start and size fields, and data beginning with the `====0.000000-D\n` prefix. Firmware ramoops is preferred over the board description fallback. Both QEMU boards reserve 64 KiB of ramoops memory with `record-size = 0x4000`; the Galaxy A30s uses its board-description fallback at `0xba400000`.
- **Fakes:** in-memory MMIO and interrupt stand-ins enabled with the `test-support` feature, so drivers can be tested on the host without hardware.

### Kernel board features

The kernel's driver crates are optional and selected by board feature. `qemu-virt-aarch64` enables `driver-pl011` and `driver-gic-v3`; `qemu-virt-riscv64` enables `driver-ns16550` and `driver-plic`; `galaxy-a30s` enables `driver-gic-v2` and `driver-s3c2410`, selects `devices/galaxy-a30s/device.toml` and has no required console driver. The default feature set is empty, so build, clippy and boot commands must pass a board feature, for example `--features spellx-kernel/qemu-virt-aarch64` or `--features spellx-kernel/galaxy-a30s`. Test images use extra features instead of boot arguments: `selftest` reports the runtime boot fields, memory-map summary, interrupt-controller name, version and grouping, timer frequency and interrupt firing count, timer interval statistics, watchdog state, peak painted stack use and per-test results for timer sleep, timer intervals, serial echo when present, allocation restoration, userspace init and child execution, rights reduction, stale handle rejection, handle transfer, oversized message rejection, bad user pointer rejection, peer closure, ring completion, user fault isolation, userspace frame restoration, stack bound and CPU parking; it writes `SELFTEST PASS` or `SELFTEST FAIL` to the ramoops record, and on the A30s writes the record to TWRP pmsg at `0x92404000` and returns through PMU `SWRESET` with the recovery reason and armed watchdog; on QEMU it resets through PSCI when no serial console is present. `selftest-wx` writes to kernel text to verify the permission fault; `a30s-probe` runs normal kernel initialisation, writes and prints one ramoops record `probe: runtime_base=0x... entry_el=... dtb_pointer=0x...` followed by the early boot log, arms the Samsung recovery reboot reason and S3C2410 watchdog after final device mappings, writes a TWRP pmsg record at `0x92404000`, waits `auto_reboot_seconds` from `device.toml` (default 5 seconds), prints `probe: auto-reboot in <seconds>s` and `probe: delay complete`, then prints `probe: resetting through PMU SWRESET` and writes PMU `SWRESET` with a PSCI fallback; it prints the failure and halts if the record write fails or reset is unavailable or returns. The watchdog and recovery reason make hangs reset back to TWRP, and `RamoopsRegion::write_panic_record` cleans cache lines before reset. `auto-reboot` applies the same wait and PSCI reset after normal kernel initialisation when enabled; default builds halt instead. `SPELLX_AUTO_REBOOT_SECONDS` overrides the metadata delay at build time. The embedded devicetree path has no kernel command line for test flags. `Timer::busy_wait` uses the architected counter without timer init or interrupts, so the delay works before the timer driver is initialised.

### Testing

Driver and framework logic is tested on the host with `cargo test --workspace --exclude spellx-kernel`. This includes `tools/metadata` tests and `tools/bootimg` tests for boot image parsing, building, arm64 Image header validation and the A30s scripts. Host clippy covers all host targets including tests with `cargo clippy --workspace --all-targets --exclude spellx-kernel --features framework/test-support`. These tests run against the framework fakes and never touch real hardware. `scripts/check-wording.sh` checks tracked files for forbidden planning wording, home paths, user names and other local-detail patterns; patterns are built at runtime so the script does not match itself. `scripts/check-quirks.sh` verifies that every quirk names an existing driver test. `.cargo/config.toml` selects `scripts/rustc-wrapper.sh`, which resolves the repository root with `git rev-parse --show-toplevel` and passes `--remap-path-prefix=<root>=.` so debug and panic paths stay repository-relative. Scripts resolve the repository root the same way.

Boot tests build the kernel for each architecture with its board feature and run it in QEMU: `scripts/run-qemu-aarch64.sh` and `scripts/run-qemu-riscv64.sh` check that the kernel reaches the serial console and prints `SpellX`. `scripts/run-qemu-aarch64-relocated.sh` relocates the AArch64 ELF load segments and entry point by `+0x02000000` while avoiding the QEMU ramoops region and checks that the relocated boot prints `SpellX`, `psci:`, `boot: mode=EL1`, `memory: total=` and `protections: wxn=`. `scripts/run-qemu-probe.sh` builds `qemu-virt-aarch64` with `a30s-probe` and `SPELLX_AUTO_REBOOT_SECONDS=1`, then checks the probe line, record status, auto-reboot line and PSCI fallback. `scripts/run-qemu-selftest.sh <arch>` sends a byte over the serial port and checks the timer frequency and interrupt count, timer interval statistics, sleep timing, echo, allocation counters, userspace init and child scenarios, user selftest results, user fault isolation, userspace frame restoration, stack peak bound, controller and boot report lines and `SELFTEST PASS`. `scripts/run-qemu-selftest-wx.sh <arch>` checks the permission fault report line. CI runs host tests, host and target clippy, both boot scripts including the relocated AArch64 and probe scripts, both selftest scripts and the text-write selftest for both architectures. CI installs `device-tree-compiler` and QEMU from a cached package set on warm runs so jobs do not depend on apt mirrors each run. CI also compiles every `devices/*/devicetree.dts` with `dtc`, runs `cargo test -p metadata`, runs `bootimg` tests and clippy, and runs the `a30s-image` job after all other checks. That job builds the `galaxy-a30s` boot, selftest and probe kernels with `scripts/a30s-boot-image.sh`, validates each kernel and image with `bootimg validate-kernel` and `bootimg check --require-kernel-header`, writes `.sha256` sidecars and `.ci` markers, and on pushes to `main` uploads `boot.img`, `boot-selftest.img`, `boot-probe.img` and their sidecars as `a30s-boot-artifacts`. `scripts/a30s-fetch-image.sh` accepts only a successful `CI` push run on `main` with a matching head SHA (or an explicit verified `--run-id`), verifies hashes and CI markers, and atomically installs the images plus `.fetched` provenance sidecars; `scripts/a30s-flash.sh` requires those sidecars matching the current git HEAD, the backup hash, boot image validation and Heimdall device detection before its confirmed `heimdall flash --BOOT`; no local rebuild is flashable. `scripts/a30s-autonomous-probe.sh` uses TWRP adb, `adb shell reboot download`, the verified flash script, recovery waiting and `scripts/a30s-read-log.sh` to run the probe or `--selftest` loop without button presses, with an optional `--restore` pass that restores the verified original BOOT backup through TWRP adb and reboots back into TWRP without starting the restored image. CI does not require a phone or Heimdall. The Galaxy A30s has not been validated on physical hardware.

### Toolchain

The toolchain is pinned in `rust-toolchain.toml` to the dated nightly `nightly-2026-12-19` with `rust-src`, `llvm-tools`, `rustfmt`, `clippy` and the `aarch64-unknown-none` and `riscv64gc-unknown-none-elf` targets. Workspace lints deny compiler warnings and forbid `unsafe_code`; clippy denies `panic`, `unwrap_used`, `expect_used` and `indexing_slicing`. The workspace profiles use `panic = "abort"` because the bare-metal kernel has no unwinding runtime. `.cargo/config.toml` sets no default build target so host tests build for the host while kernel builds select a bare-metal target explicitly, and it selects `scripts/rustc-wrapper.sh` for repository-relative path remapping.

## Handles

Every kernel object is reached through a handle: a process-local, typed reference with a set of rights. There are no global names. A process can only use the objects it was given.

Handles can be duplicated with fewer rights and transferred over channels. Rights can be reduced, never raised.

## IPC

- **Channels** carry messages. A message holds bytes and handles.
- **Rings** are shared-memory queues for submissions and completions, used for I/O and event delivery.
- The native ABI is asynchronous. A blocking call is a submission followed by a wait.
- Data copied from userspace is copied first and validated after, so it cannot change between the check and the use.

## System call ABIs

SpellX has two ABIs:

1. **Native:** handles, channels and rings, described in the IDL.
2. **Linux compatibility:** a separate kernel module that implements Linux system calls on top of native objects, so unmodified Linux programs can run.

## Scheduling

The scheduler is energy-aware and supports heterogeneous CPU clusters. CPU capacities and the energy model are read from the devicetree. Tasks are placed on the cluster that meets their demand at the lowest energy cost.

## Power management

Devices are off by default.

- A driver holds clock, regulator and power-domain handles for as long as it needs the hardware.
- When the last handle is released, the framework gates the resource.
- Wakeups come from named wake sources, so every wakeup can be attributed.
- Power-up and power-down order follows the dependency graph from the devicetree.

System states: Active, Idle, Doze, Suspend, Off.
Device states: On, Idle, Retention, Off.

## Adding a device

1. If the SoC is new, add its shared support under `chips/<soc>/`.
2. Create `devices/<name>/` with a `device.toml` and the board's devicetree.
3. Implement only what is specific to the board. Everything else comes from `chips/`, `drivers/` and `class/`.

## Current framework and boot support

The framework boots both architectures in their privileged kernel mode, parses the devicetree in place, probes board drivers, initialises physical frames and final high-half page tables with W^X enforcement, reports active protections, handles faults, dispatches interrupt controllers, runs a tickless timer and an interrupt-driven executor, and provides a global heap. Both QEMU boards boot with interrupt-driven serial, a spinlock-protected controller dispatch path, ramoops records from firmware or board descriptions and selftest images for timer and interval statistics, echo, allocation, userspace handles and channels, user-mode syscalls, user fault isolation, stack bound and text-write protection. The kernel services layer provides generation-checked handle tables, typed objects and rights, channels with moved handles, events, memory objects, user address spaces, spawn, process waiting, cooperative scheduling and submission and completion rings for channel reads. The Galaxy A30s board description, `galaxy-a30s` kernel feature, GIC-400 and S3C2410 watchdog driver, PSCI reset and parking support, simple-framebuffer text console, boot image tool, CI artifact fetch and flash scripts, configurable auto-reboot delay and the `a30s-probe` runtime boot probe are in the tree; the board has not been validated on physical hardware for this change. The system still lacks the energy-aware scheduler, Linux compatibility, demand paging, buses, GPU support and physical-hardware validation of this change.
